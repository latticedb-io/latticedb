//! T-407, the real binary — a backup and its restore (SPEC-02 §12.28,
//! §12.42; DEC-42): `database export` is one checkpoint and then the live
//! file set; `database import` verifies the export, restores it, opens it
//! under SPEC-03 §8 and replays it twice. The restored database is the
//! source's twin and goes on from its last LSN. SFT-6.3 at the integration
//! level, in DEC-28's reading: the segments the checkpoints sealed are in
//! the export — present, and importable.

use lattice_storage::backup;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Output;

const SCHEMA: &str = "graph create pm \"Project management\"
key-type create ordinal dense ordinal
attr create title string
set create task_meta scalar title
model create task_flow finalizing --initial open open running done@success failed@failure
transition add start --model task_flow --from open --to running --actor human
transition add complete --model task_flow --from running --to done --actor human
transition add fail --model task_flow --from running --to failed --actor human
node-type create project \"Project\" --model task_flow --key-type ordinal --set task_meta
";

/// A fresh Host directory, and a work directory beside it (never inside: a
/// Host with foreign content is refused).
struct Lab {
    /// The tree the lab lives in: the scratch that removes it when the test
    /// passes. Read by nothing — held, for its drop.
    _base: latticedb_tests::scratch::Scratch,
    host: PathBuf,
    work: PathBuf,
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{text:?}: {e}"))
}

fn one_json(text: &str) -> Value {
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "one record: {text}");
    json(lines[0])
}

fn run(args: &[String]) -> (i32, String, String) {
    // Through the evidence recorder (TASKS.md T-509).
    let mut argv = vec![env!("CARGO_BIN_EXE_latticedb-cli").to_string()];
    argv.extend_from_slice(args);
    let Output {
        status,
        stdout,
        stderr,
    } = latticedb_tests::evidence::output(&argv, |command| command.output())
        .expect("the binary spawns");
    (
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

fn files_under(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).expect("read dir") {
            let entry = entry.expect("entry");
            let path = entry.path();
            if entry.file_type().expect("type").is_dir() {
                walk(&path, root, out);
            } else {
                out.push(
                    path.strip_prefix(root)
                        .expect("under")
                        .to_str()
                        .expect("utf8")
                        .to_string(),
                );
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("dir");
    for entry in std::fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).expect("copy");
        }
    }
}

impl Lab {
    fn new(name: &str) -> Self {
        let base = latticedb_tests::scratch::Scratch::made(&format!("export-{name}"));
        let lab = Self {
            host: base.join("host"),
            work: base.join("work"),
            _base: base,
        };
        std::fs::create_dir_all(&lab.host).expect("host dir");
        std::fs::create_dir_all(&lab.work).expect("work dir");
        lab
    }

    /// `latticedb-cli --host … --profile dev [--db …] [--format json] …`.
    fn cli(&self, key: &str, json_out: bool, args: &[&str]) -> (i32, String, String) {
        let mut all: Vec<String> = vec![
            "--host".into(),
            self.host.to_str().expect("utf8").into(),
            "--profile".into(),
            "dev".into(),
        ];
        if !key.is_empty() {
            all.extend(["--db".into(), key.into()]);
        }
        if json_out {
            all.extend(["--format".into(), "json".into()]);
        }
        all.extend(args.iter().map(|s| (*s).to_string()));
        run(&all)
    }

    fn ok(&self, key: &str, args: &[&str]) -> String {
        let (code, stdout, stderr) = self.cli(key, false, args);
        assert_eq!(code, 0, "{args:?} must succeed; stderr: {stderr}");
        stdout
    }

    fn record(&self, key: &str, args: &[&str]) -> Value {
        let (code, stdout, stderr) = self.cli(key, true, args);
        assert_eq!(code, 0, "{args:?} must succeed; stderr: {stderr}");
        one_json(&stdout)
    }

    fn fails(&self, key: &str, code: u8, args: &[&str]) -> String {
        let (got, stdout, stderr) = self.cli(key, false, args);
        assert_eq!(got, i32::from(code), "{args:?}: stderr: {stderr}");
        assert!(
            stdout.is_empty(),
            "a failure writes nothing to stdout: {stdout}"
        );
        stderr
    }

    fn write(&self, name: &str, text: &str) -> String {
        let path = self.work.join(name);
        std::fs::write(&path, text).expect("write file");
        path.to_str().expect("utf8").to_string()
    }

    /// `create-node --graph pm --type project title=P<i>`, `count` times.
    fn nodes(&self, name: &str, count: usize) -> String {
        let lines: String = (0..count)
            .map(|i| format!("create-node --graph pm --type project title=P{i}\n"))
            .collect();
        self.write(name, &lines)
    }

    fn path(&self, name: &str) -> String {
        let path = self.work.join(name);
        path.to_str().expect("utf8").to_string()
    }
}

/// What a journal directory replays to: last LSN, segments, committed txns.
fn replay(journal: &Path) -> (u64, u32, usize) {
    let mut txns = 0usize;
    let info = lattice_storage::journal::recover(journal, |_| txns += 1).expect("it replays");
    (info.last_lsn, info.segments, txns)
}

/// Export, then import into another Host: the restored database digests to
/// the source's own replay identity, at the same last LSN, under the same
/// id — and goes on from there.
#[test]
fn export_then_import_restores_the_database_whole() {
    let lab = Lab::new("round-trip");
    lab.ok("", &["database", "create", "pm"]);
    lab.ok("pm", &["schema", "apply", &lab.write("schema.txt", SCHEMA)]);

    // Three rounds with a checkpoint between each: every checkpoint seals
    // a segment (SPEC-03 §6).
    lab.ok("pm", &["script", &lab.nodes("1.txt", 3)]);
    lab.ok("pm", &["checkpoint"]);
    lab.ok("pm", &["script", &lab.nodes("2.txt", 2)]);
    lab.ok("pm", &["checkpoint"]);
    lab.ok("pm", &["script", &lab.nodes("3.txt", 2)]);
    let pm = lab.host.join("pm");
    let sealed = std::fs::read_dir(pm.join("journal"))
        .expect("journal")
        .count();
    assert_eq!(sealed, 3, "two checkpoints sealed two segments");

    // The standing before the export: the registry's view of the MANIFEST,
    // and the open database's last LSN.
    let standing = lab.record("", &["database", "status", "pm"]);
    let live = lab.record("pm", &["status"]);
    let (generation, snapshot, parts) = (
        standing["generation"].as_u64().expect("generation"),
        standing["snapshot_id"].as_u64().expect("snapshot"),
        standing["parts"].as_u64().expect("parts") as usize,
    );
    let lsn = live["last_lsn"].as_u64().expect("lsn");
    let twin = lab.record("pm", &["verify"]);
    assert_eq!(twin["verified"], true);
    assert_eq!(twin["last_lsn"], lsn);

    // The export: one more checkpoint, then everything.
    let export = lab.path("export");
    let exported = lab.record("", &["database", "export", "pm", "--to", &export]);
    assert_eq!(exported["key"], "pm");
    assert_eq!(exported["database_id"], 1);
    assert_eq!(
        exported["generation"],
        generation + 1,
        "the export is one checkpoint first"
    );
    assert_eq!(exported["snapshot_id"], snapshot + 1);
    assert_eq!(exported["created_lsn"], lsn, "a checkpoint moves no LSN");
    assert_eq!(
        exported["files"],
        3 + parts + 4,
        "the MANIFEST, the sidecar, the snapshot, the parts, four segments"
    );
    assert_eq!(exported["path"], export.as_str());
    let digest = exported["list_crc"].as_str().expect("list_crc");
    assert_eq!(digest.len(), 8, "{digest}");
    assert!(
        digest
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    let files = files_under(Path::new(&export));
    assert_eq!(files.len(), 4 + parts + 4, "the listed files and EXPORT");
    assert!(files.contains(&"EXPORT".to_string()));
    assert_eq!(
        std::fs::read_dir(Path::new(&export).join("journal"))
            .expect("journal")
            .count(),
        4,
        "every segment, the one the export's checkpoint opened included"
    );

    // SFT-6.3, the export's half: the sealed segments are present, and
    // the exported journal replays to exactly what the source's does.
    let exported_journal = Path::new(&export).join("journal");
    assert_eq!(
        replay(&exported_journal),
        replay(&pm.join("journal")),
        "importable: the same LSNs, the same transactions"
    );
    assert_eq!(replay(&exported_journal).1, 4);
    assert_eq!(replay(&exported_journal).0, lsn);

    // In text, the same facts.
    let text = lab.ok(
        "",
        &[
            "database",
            "export",
            "pm",
            "--to",
            &lab.path("export-again"),
        ],
    );
    assert!(
        text.starts_with("key          pm\ndatabase_id  1\n"),
        "a record in text: {text}"
    );
    assert!(text.contains(&format!("created_lsn  {lsn}\n")), "{text}");

    // Into another Host: verified, restored, registered under its own id.
    let other = Lab::new("other-host");
    let imported = other.record("", &["database", "import", "pm", "--from", &export]);
    for field in [
        "key",
        "database_id",
        "generation",
        "snapshot_id",
        "created_lsn",
        "files",
        "bytes",
    ] {
        assert_eq!(imported[field], exported[field], "{field}: {imported}");
    }
    assert_eq!(imported["last_lsn"], lsn);
    assert_eq!(
        imported["state"], twin["state"],
        "replay identity (SPEC-03 D2): the restored database is the source's twin"
    );
    assert_eq!(imported["verified"], true);
    assert_eq!(imported["served"], "when the Host next starts");
    assert_eq!(
        imported["path"],
        other.host.join("pm").to_str().expect("utf8")
    );
    let text_host = Lab::new("other-host-text");
    let imported_text = text_host.ok(
        "",
        &[
            "--format", "text", "database", "import", "pm", "--from", &export,
        ],
    );
    assert!(
        imported_text.contains("served       when the Host next starts\n"),
        "{imported_text}"
    );
    let listed = other.ok("", &["--format", "json", "database", "list"]);
    assert_eq!(
        json(listed.lines().next().expect("a row")),
        serde_json::json!({"key": "pm", "database_id": 1, "path": "pm", "present": true})
    );
    assert_eq!(listed.lines().count(), 1);
    let next = other.record("", &["database", "create", "ops"]);
    assert_eq!(next["database_id"], 2, "nothing is reissued");

    // The restored database lives — its schema came with it: it writes on
    // from the last LSN, and its replay identity is its own from then on.
    let script = (0..2)
        .map(|i| format!("create-node --graph pm --type project title=R{i}\n"))
        .collect::<String>();
    other.ok("pm", &["script", &other.write("4.txt", &script)]);
    let after = other.record("pm", &["status"]);
    assert!(after["last_lsn"].as_u64().expect("lsn") > lsn, "{after}");
    let grown = other.record("pm", &["verify"]);
    assert_eq!(grown["verified"], true);
    assert_ne!(grown["state"], twin["state"], "a database that moved on");

    // The export is untouched by the restore that read it.
    let manifest = backup::verify_dir(Path::new(&export)).expect("still whole");
    assert_eq!(manifest.created_lsn, lsn);
    assert_eq!(manifest.files.len(), 3 + parts + 4);
}

/// Through the binary, every refusal is by name: usage, an unknown key, a
/// destination that holds anything, an export that is not one or is damaged,
/// a key whose database is there.
#[test]
fn export_and_import_refuse_by_name_through_the_binary() {
    let lab = Lab::new("refusals");
    // Usage: the flags each verb needs, and one it does not take.
    let stderr = lab.fails("", 2, &["database", "export", "pm"]);
    assert!(stderr.contains("needs --to <dir>"), "{stderr}");
    let stderr = lab.fails("", 2, &["database", "import", "pm"]);
    assert!(stderr.contains("needs --from <dir>"), "{stderr}");
    let stderr = lab.fails("", 2, &["database", "export", "pm", "--from", "x"]);
    assert!(stderr.contains("unknown flag `--from`"), "{stderr}");

    // An unknown key.
    let stderr = lab.fails(
        "",
        1,
        &["database", "export", "nosuch", "--to", &lab.path("x")],
    );
    assert!(stderr.contains("unknown database `nosuch`"), "{stderr}");

    lab.ok("", &["database", "create", "pm"]);
    lab.ok("pm", &["schema", "apply", &lab.write("schema.txt", SCHEMA)]);
    lab.ok("pm", &["script", &lab.nodes("1.txt", 2)]);
    let before = lab.record("pm", &["status"]);

    // A destination that holds anything: refused, and nothing changed.
    let taken = PathBuf::from(lab.path("taken"));
    std::fs::create_dir_all(&taken).expect("dir");
    std::fs::write(taken.join("keep"), b"kept").expect("file");
    let stderr = lab.fails(
        "",
        1,
        &["database", "export", "pm", "--to", &lab.path("taken")],
    );
    assert!(stderr.contains("an export never overwrites"), "{stderr}");
    assert_eq!(files_under(&taken), vec!["keep".to_string()]);
    assert_eq!(
        lab.record("pm", &["status"]),
        before,
        "a refused export changes nothing"
    );

    let export = lab.path("export");
    lab.record("", &["database", "export", "pm", "--to", &export]);

    // Not an export.
    let empty = lab.path("empty");
    std::fs::create_dir_all(&empty).expect("dir");
    let stderr = lab.fails("", 1, &["database", "import", "restored", "--from", &empty]);
    assert!(stderr.contains("not an export"), "{stderr}");

    // A damaged one: the file and what differs.
    let damaged = lab.path("damaged");
    copy_tree(Path::new(&export), Path::new(&damaged));
    let manifest = backup::verify_dir(Path::new(&damaged)).expect("whole before the damage");
    let part = manifest
        .files
        .iter()
        .find(|f| f.path.starts_with("parts/"))
        .expect("a part");
    let path = Path::new(&damaged).join(&part.path);
    let mut bytes = std::fs::read(&path).expect("part");
    bytes[0] ^= 0x20;
    std::fs::write(&path, &bytes).expect("part");
    let stderr = lab.fails(
        "",
        1,
        &["database", "import", "restored", "--from", &damaged],
    );
    assert!(
        stderr.contains(&format!("export {damaged}: {}: CRC32C", part.path)),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("the EXPORT says {:08x}", part.crc)),
        "{stderr}"
    );
    assert!(
        !lab.host.join("restored").exists(),
        "nothing was copied or registered"
    );
    assert_eq!(
        lab.ok("", &["database", "list"]),
        "key  database_id  path  present\npm   1            pm    true\n",
        "only the source is registered: nothing by the refused imports"
    );
    assert!(!lab.host.join("restored").exists());

    // The same Host holds the export's database: another key is refused —
    // the id is `pm`'s — and `pm` itself is never replaced.
    let stderr = lab.fails("", 1, &["database", "import", "copy", "--from", &export]);
    assert!(
        stderr.contains("database `pm` holds id 1; the export is of that database"),
        "{stderr}"
    );
    let stderr = lab.fails("", 1, &["database", "import", "pm", "--from", &export]);
    assert!(
        stderr.contains("a restore never replaces a database"),
        "{stderr}"
    );
    assert_eq!(
        lab.ok("", &["database", "list"]),
        "key  database_id  path  present\npm   1            pm    true\n",
    );
    assert!(!lab.host.join("copy").exists());
}

/// The usage text names both verbs.
#[test]
fn the_binary_lists_the_new_verbs_in_its_usage() {
    let (code, stdout, _) = run(&["--help".to_string()]);
    assert_eq!(code, 0);
    assert!(
        stdout.contains("database export <key> --to <dir>"),
        "{stdout}"
    );
    assert!(
        stdout.contains("database import <key> --from <dir>"),
        "{stdout}"
    );
}
