//! T-322 acceptance — the Host database registry (P6; ARCHITECTURE §4 "The
//! Host directory and its registry"; BACKLOG SQ-07):
//!
//! - a created database is registered with a fresh id and opens by key;
//! - ids are never reissued across create → drop → create;
//! - a crash between create and register leaves no registered ghost, and the
//!   leftover directory is refused by name;
//! - the registry text is a pure function of its content; bytes that are not
//!   a well-formed registry never load;
//! - a database that is open in another writer is not dropped from under it;
//! - concurrent Hosts mutating under the Host lock lose no update;
//! - nothing is adopted silently; database keys follow the key grammar.

use lattice_core::value::Value;
use lattice_schema::entities::*;
use lattice_schema::key::Key;
use lattice_schema::txn::SchemaOp;
use lattice_tx::{Command, KernelLimits, KernelOptions, Reply, Subject};
use latticedb::host::{Host, HostError, REGISTRY_FILE, REGISTRY_TMP_FILE};
use std::path::Path;

/// A scratch directory (TASKS.md T-525): never a name that exists,
/// removed when the test that owns it passes, kept when it fails.
fn test_dir(name: &str) -> latticedb_tests::scratch::Scratch {
    latticedb_tests::scratch::Scratch::new(&format!("host-{name}"))
}

fn key(s: &str) -> Key {
    Key::parse(s).expect("fixture key")
}

/// Explicit kernel options — the Host passes them to the kernel; the config
/// wiring is T-316.
fn options() -> KernelOptions {
    KernelOptions {
        limits: KernelLimits {
            journal_max_segment_bytes: 1 << 20,
            watch_buffer_events: 4096,
            reader_grace_secs: 0,
            node_read_preview_cells: 4,
            journal_max_record_bytes: lattice_storage::journal::MAX_RECORD_BYTES,
            checkpoint_journal_bytes: 0,
            zstd_level: 3,
            zstd_min_part_bytes: 0,
        },
        cursor_idle_ttl_us: 60_000_000,
        clock: std::sync::Arc::new(|| 0),
    }
}

fn tiny_schema() -> Vec<SchemaOp> {
    vec![
        SchemaOp::CreateGraph(GraphSchema {
            key: key("g"),
            display_name: "G".into(),
            created_at_us: 0,
        }),
        SchemaOp::CreateKeyType(KeyTypeDef {
            key: key("ordinal"),
            density: Density::Dense,
            axis: AxisKind::Ordinal,
        }),
        SchemaOp::CreateAttribute(AttributeDef {
            key: key("name"),
            attr_type: AttrType::Scalar(ScalarType::String),
            required: false,
            default: None,
            codec_override: None,
            monotonicity: Monotonicity::None,
            write_scope: None,
        }),
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("m"),
                ModelClass::Endless,
                vec![State {
                    key: key("live"),
                    name: "Live".into(),
                    success_terminal: false,
                    failure_terminal: false,
                }],
                key("live"),
            )
            .expect("model"),
        ),
        SchemaOp::CreateAttributeSet(AttributeSet {
            key: key("meta"),
            kind: SetKind::ScalarSet,
            members: vec![key("name")],
            write_scope: None,
        }),
        SchemaOp::CreateNodeType(NodeType {
            key: key("thing"),
            display_name: "Thing".into(),
            parent_type: None,
            state_model: key("m"),
            attribute_sets: vec![key("meta")],
            key_type: key("ordinal"),
            state_locks: Vec::new(),
        }),
    ]
}

fn subject() -> Subject {
    Subject::trusted("host-test")
}

/// Install the tiny schema and write one named node; returns the node id.
fn write_named(kernel: &mut lattice_tx::Kernel, name: &str) -> u32 {
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: tiny_schema() })
        .expect("schema");
    match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("g"),
                node_type: key("thing"),
                parent: None,
                attrs: vec![(key("name"), Value::str(name).expect("name"))],
            },
        )
        .expect("create node")
    {
        Reply::Created(id) => id.0,
        other => panic!("expected Created, got {other:?}"),
    }
}

/// The `name` cells of every live node, sorted — what a database holds.
fn names(kernel: &mut lattice_tx::Kernel) -> Vec<String> {
    let state = kernel.state();
    let name = state
        .schema
        .attr_id_lineage()
        .get(&key("name"))
        .expect("name attribute")
        .0;
    let mut out: Vec<String> = state
        .machine()
        .cells()
        .filter(|((node, attr, _), _)| attr.0 == name && state.arrays().is_alive(*node))
        .map(|(_, cell)| match &cell.value {
            Value::Str(s) => s.to_string(),
            other => panic!("name is a string, got {other:?}"),
        })
        .collect();
    out.sort();
    out
}

fn registry_text(dir: &Path) -> String {
    std::fs::read_to_string(dir.join(REGISTRY_FILE)).expect("registry readable")
}

fn write_registry(dir: &Path, text: &str) {
    std::fs::write(dir.join(REGISTRY_FILE), text).expect("registry writable");
}

/// T-322: create registers the database with the first id; it opens by key
/// with that id; a second database gets the next id; `list` reports both.
#[test]
fn create_registers_a_fresh_id_and_the_database_opens_by_key() {
    let dir = test_dir("create");
    let mut host = Host::open(&dir).expect("an absent directory is an uninitialized Host");
    assert!(
        !host.initialized(),
        "nothing is written before the first create"
    );
    assert!(
        !dir.exists(),
        "and nothing is created before the first create"
    );

    let pm = host.create_database("pm", &options()).expect("create pm");
    assert_eq!(pm.database_id, 1);
    assert_eq!(pm.path, dir.join("pm"));
    assert!(host.initialized(), "the first create writes the registry");

    let ops = host.create_database("ops", &options()).expect("create ops");
    assert_eq!(ops.database_id, 2, "ids advance by one");

    let (mut kernel, report) = host.open_database("pm", options()).expect("open pm by key");
    assert_eq!(
        kernel.database_id(),
        1,
        "the kernel carries the registry's id"
    );
    assert_eq!(report.last_lsn, 0, "a fresh database has an empty journal");
    write_named(&mut kernel, "in pm");
    kernel.close().expect("close");

    let (mut other, _) = host
        .open_database("ops", options())
        .expect("open ops by key");
    write_named(&mut other, "in ops");
    other.close().expect("close");

    let (mut again, _) = host.open_database("pm", options()).expect("reopen pm");
    assert_eq!(names(&mut again), ["in pm"], "each key is its own database");
    again.close().expect("close");

    let listed: Vec<(String, u32, bool)> = host
        .list()
        .into_iter()
        .map(|d| (d.key, d.database_id, d.present))
        .collect();
    assert_eq!(
        listed,
        [("ops".to_string(), 2, true), ("pm".to_string(), 1, true)],
        "listed in key order with id and presence"
    );
    assert_eq!(host.resolve("ops").expect("resolve"), (2, dir.join("ops")));
}

/// T-322: a dropped database's id stays retired.
#[test]
fn ids_are_never_reissued_across_drop_and_create() {
    let dir = test_dir("ids");
    let mut host = Host::open(&dir).expect("host");
    host.create_database("pm", &options()).expect("pm = 1");
    host.create_database("ops", &options()).expect("ops = 2");
    let dropped = host.drop_database("pm").expect("drop pm");
    assert_eq!(dropped.database_id, 1);
    assert!(!dir.join("pm").exists(), "the directory is removed");

    let again = host.create_database("pm", &options()).expect("pm again");
    assert_eq!(again.database_id, 3, "the retired id 1 is not reissued");
    assert_eq!(host.next_database_id(), 4);
    assert!(
        registry_text(&dir).contains("next_database_id = 4"),
        "the counter is on disk: {}",
        registry_text(&dir)
    );
}

/// T-322: the order create → register means a crash in between leaves an
/// UNREGISTERED directory and a burned id — never a registered ghost. The
/// leftover is refused by name, the registry is untouched, and once the
/// operator removes it the key is free again under a NEW id.
#[test]
fn a_crash_between_create_and_register_leaves_no_registered_ghost() {
    let dir = test_dir("ghost");
    let mut host = Host::open(&dir).expect("host");
    host.create_database("first", &options())
        .expect("first = 1");
    // The crash, built by hand: id 2 reserved (the counter advanced), the
    // database directory created, the entry never written.
    write_registry(
        &dir,
        "next_database_id = 3\n\n[databases.first]\ndatabase_id = 1\npath = \"first\"\n",
    );
    let ghost = dir.join("ghost");
    lattice_tx::Kernel::create(&ghost, 2, options())
        .expect("the database of the interrupted create")
        .close()
        .expect("close");
    let before = registry_text(&dir);

    let err = host
        .create_database("ghost", &options())
        .expect_err("an unregistered directory is in the way");
    assert_eq!(
        err,
        HostError::Occupied {
            path: ghost.clone()
        }
    );
    assert_eq!(registry_text(&dir), before, "the registry is untouched");
    let keys: Vec<String> = host.list().into_iter().map(|d| d.key).collect();
    assert_eq!(keys, ["first"], "no ghost is registered");
    assert_eq!(host.next_database_id(), 3, "the burned id stays burned");

    std::fs::remove_dir_all(&ghost).expect("the operator removes the leftover");
    let created = host
        .create_database("ghost", &options())
        .expect("the key is free again");
    assert_eq!(
        created.database_id, 3,
        "under the next id, never the burned one"
    );
    let (kernel, _) = host.open_database("ghost", options()).expect("opens");
    assert_eq!(kernel.database_id(), 3);
    kernel.close().expect("close");
}

/// T-322: the registry text is a pure function of its content, and bytes
/// that are not a well-formed registry never load — reversed, inconsistent,
/// or carrying something the registry does not define.
#[test]
fn registry_text_is_deterministic_and_broken_bytes_never_load() {
    let a_dir = test_dir("text-a");
    let b_dir = test_dir("text-b");
    for dir in [&a_dir, &b_dir] {
        let mut host = Host::open(dir).expect("host");
        host.create_database("pm", &options()).expect("pm");
        host.create_database("ops", &options()).expect("ops");
    }
    let text = registry_text(&a_dir);
    assert_eq!(text, registry_text(&b_dir), "equal registries, equal bytes");
    assert_eq!(
        text,
        "# LatticeDB host registry (ARCHITECTURE §4). Replaced atomically by `latticedb-cli\n\
         # database`; change it with the CLI, never by hand.\n\
         next_database_id = 3\n\n[databases.ops]\ndatabase_id = 2\npath = \"ops\"\n\n\
         [databases.pm]\ndatabase_id = 1\npath = \"pm\"\n"
            .to_string(),
        "the whole file, byte for byte"
    );

    let dir = test_dir("broken");
    std::fs::create_dir_all(&dir).expect("dir");
    let good = "next_database_id = 2\n\n[databases.pm]\ndatabase_id = 1\npath = \"pm\"\n";
    let mut reversed = good.as_bytes().to_vec();
    reversed.reverse();
    write_registry(&dir, std::str::from_utf8(&reversed).expect("ascii"));
    assert!(
        matches!(Host::open(&dir), Err(HostError::Registry { .. })),
        "reversed bytes never parse"
    );

    for (label, broken) in [
        (
            "id not below the counter",
            "next_database_id = 2\n\n[databases.pm]\ndatabase_id = 5\npath = \"pm\"\n",
        ),
        ("zero counter", "next_database_id = 0\n"),
        (
            "id used twice",
            "next_database_id = 3\n\n[databases.pm]\ndatabase_id = 1\npath = \"pm\"\n\n[databases.ops]\ndatabase_id = 1\npath = \"ops\"\n",
        ),
        (
            "path leaves the Host",
            "next_database_id = 2\n\n[databases.pm]\ndatabase_id = 1\npath = \"../elsewhere\"\n",
        ),
        (
            "absolute path",
            "next_database_id = 2\n\n[databases.pm]\ndatabase_id = 1\npath = \"/tmp/x\"\n",
        ),
        (
            "key outside the grammar",
            "next_database_id = 2\n\n[databases.PM]\ndatabase_id = 1\npath = \"pm\"\n",
        ),
        ("unknown field", "next_database_id = 2\nextra = 1\n"),
        (
            "unknown entry field",
            "next_database_id = 2\n\n[databases.pm]\ndatabase_id = 1\npath = \"pm\"\nowner = \"x\"\n",
        ),
    ] {
        write_registry(&dir, broken);
        let err = Host::open(&dir)
            .err()
            .unwrap_or_else(|| panic!("{label} must not load"));
        assert!(matches!(err, HostError::Registry { .. }), "{label}: {err}");
    }
}

/// T-322: a database open in another writer is refused by name and stays
/// registered; once closed it drops, and the directory goes with it.
#[test]
fn drop_refuses_an_open_database_and_keeps_it_registered() {
    let dir = test_dir("drop-open");
    let mut host = Host::open(&dir).expect("host");
    let pm = host.create_database("pm", &options()).expect("pm");
    let (mut kernel, _) = host.open_database("pm", options()).expect("open pm");

    let err = host
        .drop_database("pm")
        .expect_err("an open database is not dropped");
    assert_eq!(
        err,
        HostError::InUse {
            key: "pm".into(),
            path: pm.path.clone(),
            held_by: Some(std::process::id()),
        }
    );
    let keys: Vec<String> = host.list().into_iter().map(|d| d.key).collect();
    assert_eq!(keys, ["pm"], "still registered");

    write_named(&mut kernel, "written after the refused drop");
    kernel.close().expect("close");

    let dropped = host.drop_database("pm").expect("drop after close");
    assert_eq!(dropped.database_id, pm.database_id);
    assert!(host.list().is_empty());
    assert!(!pm.path.exists(), "the directory is removed");
    assert!(
        matches!(
            host.open_database("pm", options()).err(),
            Some(HostError::UnknownDatabase { key, known }) if key == "pm" && known.is_empty()
        ),
        "an unknown key names itself and what IS registered"
    );
}

/// T-322: several Hosts in several processes' stead — one per thread — create
/// databases at once; under the Host lock every create lands with its own id.
#[test]
fn concurrent_creates_under_the_host_lock_lose_no_update() {
    const N: u32 = 16;
    let dir = test_dir("concurrent");
    let mut handles = Vec::new();
    for i in 0..N {
        let dir = dir.clone();
        handles.push(std::thread::spawn(move || {
            let mut host = Host::open(&dir).expect("host");
            let created = host
                .create_database(&format!("db{i}"), &options())
                .expect("every create lands");
            (created.key, created.database_id)
        }));
    }
    let mut created = Vec::new();
    for handle in handles {
        created.push(handle.join().expect("no panic"));
    }
    created.sort();
    // Which thread wins the lock first is not the law; these three are.
    let keys: Vec<String> = created.iter().map(|(key, _)| key.clone()).collect();
    let mut expected_keys: Vec<String> = (0..N).map(|i| format!("db{i}")).collect();
    expected_keys.sort();
    assert_eq!(keys, expected_keys, "every key created exactly once");
    let mut ids: Vec<u32> = created.iter().map(|(_, id)| *id).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        (1..=N).collect::<Vec<_>>(),
        "ids 1..=N — no gap (a lost update would repeat one), no repeat"
    );

    let host = Host::open(&dir).expect("host");
    let listed = host.list();
    let listed: Vec<(String, u32)> = listed
        .iter()
        .map(|d| (d.key.clone(), d.database_id))
        .collect();
    assert_eq!(
        listed, created,
        "the file holds exactly what the creates returned"
    );
    assert!(
        host.list().iter().all(|d| d.present),
        "every directory is a database"
    );
    assert_eq!(host.next_database_id(), N + 1);
}

/// T-322: nothing is adopted silently.
#[test]
fn nothing_is_adopted_silently() {
    let foreign = test_dir("foreign");
    std::fs::create_dir_all(&foreign).expect("dir");
    std::fs::write(foreign.join("notes.txt"), "x").expect("file");
    assert_eq!(
        Host::open(&foreign).err(),
        Some(HostError::NotAHost {
            dir: foreign.to_path_buf()
        }),
        "a directory with content and no registry is not a Host"
    );

    let stale = test_dir("stale-tmp");
    std::fs::create_dir_all(&stale).expect("dir");
    std::fs::write(stale.join(REGISTRY_TMP_FILE), "next_database_id = 7").expect("tmp");
    let mut host = Host::open(&stale).expect("a tmp is not content: an uninitialized Host");
    assert!(
        stale.join(REGISTRY_TMP_FILE).exists(),
        "opening removes nothing — the tmp may be another writer's, mid-rename"
    );
    assert!(host.list().is_empty());
    let created = host.create_database("pm", &options()).expect("pm");
    assert_eq!(
        created.database_id, 1,
        "the stale tmp's counter never counted"
    );
    assert!(
        !stale.join(REGISTRY_TMP_FILE).exists(),
        "collected under the lock, by the first mutation"
    );

    // T-517 (SPEC-02 §12.46): the generated configuration is the Host
    // directory's own file — alone it is no foreign content: an `init`
    // stopped before the registry leaves a Host that the first
    // `database create` completes. Beside anything else, it still is.
    let generated = test_dir("generated-config");
    std::fs::create_dir_all(&generated).expect("dir");
    std::fs::write(
        generated.join("config.toml"),
        "# the generated configuration\n",
    )
    .expect("the config");
    let mut host =
        Host::open(&generated).expect("a Host: its own configuration is not foreign content");
    assert!(!host.initialized(), "and not one yet");
    assert_eq!(
        host.create_database("pm", &options())
            .expect("pm")
            .database_id,
        1
    );
    assert!(
        generated.join("config.toml").exists(),
        "opening and creating touch nothing of it"
    );
    let both = test_dir("generated-and-foreign");
    std::fs::create_dir_all(&both).expect("dir");
    std::fs::write(both.join("config.toml"), "# generated\n").expect("the config");
    std::fs::write(both.join("notes.txt"), "x").expect("a file");
    assert_eq!(
        Host::open(&both).err(),
        Some(HostError::NotAHost {
            dir: both.to_path_buf(),
        }),
        "other content is still not adopted"
    );

    // The Host outlives the call, and writes here again: its directory is
    // bound, not a temporary (TASKS.md T-525).
    let dir = test_dir("empty");
    let mut host = Host::open(&dir).expect("host");
    std::fs::create_dir_all(host.dir()).expect("dir");
    let unregistered = host.dir().join("loose");
    std::fs::create_dir_all(&unregistered).expect("loose dir");
    let err = host
        .create_database("loose", &options())
        .expect_err("in the way");
    assert_eq!(
        err,
        HostError::Occupied {
            path: unregistered.clone()
        }
    );
    assert!(unregistered.is_dir(), "never replaced");
    assert!(host.list().is_empty(), "never registered");
}

/// T-322: database keys are keys (SPEC-01 §2) — clients type them.
#[test]
fn database_keys_follow_the_key_grammar() {
    let dir = test_dir("keys");
    let mut host = Host::open(&dir).expect("host");
    for bad in ["PM", "9lives", "a-b", "", "_x", "a b", "a/b"] {
        let err = host
            .create_database(bad, &options())
            .expect_err("not a key");
        assert!(
            matches!(err, HostError::InvalidKey { ref key, .. } if key == bad),
            "{bad:?}: {err}"
        );
    }
    assert!(!host.initialized(), "a refused key writes nothing");
    host.create_database("ops_2", &options()).expect("a key");
    assert_eq!(host.list().len(), 1);
}

/// T-322: a create that fails in the kernel leaves no directory behind and
/// the id it reserved stays reserved — a retry takes the next id.
#[test]
fn a_failed_create_burns_its_id_and_leaves_no_directory() {
    let dir = test_dir("failed-create");
    let mut host = Host::open(&dir).expect("host");
    // A limit above the format constant: `Kernel::create` refuses it.
    let mut broken = options();
    broken.limits.journal_max_record_bytes = lattice_storage::journal::MAX_RECORD_BYTES + 1;
    let err = host
        .create_database("pm", &broken)
        .expect_err("the kernel refuses the options");
    assert!(
        matches!(err, HostError::Kernel { ref key, .. } if key == "pm"),
        "{err}"
    );
    assert!(
        !dir.join("pm").exists(),
        "no half-created directory is left"
    );
    assert!(host.list().is_empty());
    assert_eq!(
        host.next_database_id(),
        2,
        "the in-memory registry mirrors the file: id 1 was reserved"
    );
    let retry = host.create_database("pm", &options()).expect("retry");
    assert_eq!(
        retry.database_id, 2,
        "the reserved id is not handed out twice"
    );
    assert_eq!(
        registry_text(&dir).matches("next_database_id = 3").count(),
        1
    );
}

/// SPEC-02 §12.56 (DEC-54), ED-94: a registered database whose directory
/// is gone unregisters and answers dropped — nothing is there to lock or to
/// remove. (The embedded `database drop` refused it with an I/O error, so
/// the entry went away by hand only.) No id moves, and the key is free
/// again under a fresh one.
#[test]
fn a_registered_database_with_no_directory_unregisters() {
    let dir = test_dir("drop-absent");
    let options = options();
    let mut host = Host::open(&dir).expect("host");
    host.create_database("pm", &options).expect("pm");
    let next = host.next_database_id();
    std::fs::remove_dir_all(dir.join("pm")).expect("the directory goes by hand");
    assert!(!host.list()[0].present, "registered, and absent");

    let dropped = host.drop_database("pm").expect("unregisters");
    assert_eq!((dropped.key.as_str(), dropped.database_id), ("pm", 1));
    assert!(host.list().is_empty(), "the entry went with the verb");
    assert_eq!(host.next_database_id(), next, "no id moved");
    assert!(
        !registry_text(&dir).contains("[databases.pm]"),
        "the file says it: {}",
        registry_text(&dir)
    );
    let again = host.create_database("pm", &options).expect("pm again");
    assert_eq!(again.database_id, 2, "a fresh id, never the retired one");
}

/// SPEC-02 §12.56 (DEC-54): a database is born owned where its owner is
/// named. `init`'s first database and one created over the wire take the
/// first grant from the trusted host — the role `owner`, every scope,
/// granted to the subject on the whole database — between the create and
/// the register: a registered database always opens, and always has its
/// owner. The embedded tool's create makes no grant.
#[test]
fn a_database_is_born_owned_where_its_owner_is_named() {
    let dir = test_dir("owned");
    let options = options();
    let mut host = Host::open(&dir).expect("host");
    let created = host
        .create_database_owned("pm", &options, "alice")
        .expect("pm, owned");
    assert_eq!(created.database_id, 1);

    let (owned, _) = host.open_database("pm", options.clone()).expect("opens");
    let catalog = &owned.state().schema.catalog;
    assert_eq!(
        catalog
            .roles
            .get(&key("owner"))
            .map(|role| role.scopes.clone()),
        Some(vec![
            Scope::ReadSubtree,
            Scope::WriteStructure,
            Scope::WriteAttribute,
            Scope::InvokeAction,
            Scope::Administer
        ]),
        "the owner role holds every scope"
    );
    assert_eq!(
        catalog.grants,
        vec![Grant {
            role: key("owner"),
            subject: "alice".into(),
            target: GrantTarget::Database,
        }],
        "granted to the named subject alone, on the whole database"
    );
    let owned_lsn = owned.last_lsn();
    assert_eq!(owned_lsn, 6, "two units: the role, and the grant");
    owned.close().expect("close");

    host.create_database("ops", &options)
        .expect("the embedded create");
    let (plain, _) = host.open_database("ops", options).expect("opens");
    let catalog = &plain.state().schema.catalog;
    assert!(catalog.roles.is_empty() && catalog.grants.is_empty());
    assert_eq!(plain.last_lsn(), 0, "the trusted tool grants explicitly");
    plain.close().expect("close");
}
