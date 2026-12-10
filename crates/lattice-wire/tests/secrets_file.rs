//! The secrets file (SPEC-02 §12.15): TOML, one table per subject, the
//! PostgreSQL / libpq verifier string, mode 0600, atomic replace.
//!
//! The golden verifier below was derived independently of this crate —
//! Python's `hashlib.pbkdf2_hmac` + `hmac` for the RFC 5802 §9 construction
//! — so the format AND the cryptography are pinned here, not just
//! round-tripped.

use lattice_wire::crypto::{base64_encode, hmac_sha256, pbkdf2_hmac_sha256, sha256};
use lattice_wire::scram::{DEFAULT_ITERATIONS, ScramServer, ScramVerifier};
use lattice_wire::secrets::{SecretsError, SecretsFile, random_salt};
use std::path::{Path, PathBuf};

/// RFC 5802 §9 for salt `0x0A × 16`, password "correct horse battery staple".
const GOLDEN: &str = "SCRAM-SHA-256$4096:CgoKCgoKCgoKCgoKCgoKCg==$3loHc1P0XkDCuwipRBWwASOEI3mv5QjDtKUxstEGBos=:gKVZm4orXDdHmh0NS4JcFzXg0ULLGgiOsxqGoiHco/s=";

/// A secrets file's path, in a scratch directory of its own (TASKS.md
/// T-525) — keep the directory for as long as the file is read.
fn temp_file(name: &str) -> (PathBuf, latticedb_tests::scratch::Scratch) {
    let dir = latticedb_tests::scratch::Scratch::made(&format!("wire-secrets-{name}"));
    (dir.join(format!("{name}.toml")), dir)
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).expect("meta").mode() & 0o777
}

/// The derivation matches an independent implementation, and the text form
/// round-trips.
#[test]
fn the_verifier_string_is_the_postgresql_one() {
    let verifier = ScramVerifier::derive(
        "alice",
        "correct horse battery staple",
        &[0x0A; 16],
        DEFAULT_ITERATIONS,
    );
    assert_eq!(lattice_wire::secrets::format_verifier(&verifier), GOLDEN);
    let parsed = lattice_wire::secrets::parse_verifier("alice", GOLDEN).expect("parses");
    assert_eq!(parsed, verifier);
    assert_eq!(parsed.iterations, 4096);

    let mut file = SecretsFile::default();
    file.set_password("alice", "wrong password", &[0x0A; 16])
        .expect("set");
    let wrong = file.verifier("alice").expect("present");
    assert_ne!(
        wrong.server_key, verifier.server_key,
        "the password decides the keys"
    );
}

fn nonce(n: usize) -> String {
    "n".repeat(n)
}

/// A SCRAM client's final message for a known password (RFC 5802).
fn client_final(
    password: &str,
    salt: &[u8],
    iterations: u32,
    client_first_bare: &str,
    server_first: &str,
) -> String {
    let full_nonce = server_first
        .split_once(",s=")
        .map(|(r, _)| r.strip_prefix("r=").unwrap_or("").to_string())
        .expect("r= in server-first");
    let salted = pbkdf2_hmac_sha256(password.as_bytes(), salt, iterations, 32);
    let client_key = hmac_sha256(&salted, b"Client Key");
    let stored_key = sha256(&client_key);
    let cwp = format!("c={},r={full_nonce}", base64_encode(b"n,,"));
    let auth_message = format!("{client_first_bare},{server_first},{cwp}");
    let client_signature = hmac_sha256(&stored_key, auth_message.as_bytes());
    let proof: Vec<u8> = client_key
        .iter()
        .zip(client_signature)
        .map(|(k, s)| k ^ s)
        .collect();
    format!("{cwp},p={}", base64_encode(&proof))
}

/// A verifier from the file authenticates its password and refuses another —
/// the file feeds the SCRAM server as it is.
#[test]
fn a_loaded_verifier_authenticates_its_password() {
    let mut file = SecretsFile::default();
    file.set_password("alice", "correct horse battery staple", &[0x0A; 16])
        .expect("set");
    let verifiers = file.clone().into_map();

    let (server_first, server) =
        ScramServer::handle_client_first("n,,n=alice,r=cnonce", nonce, &verifiers)
            .expect("server-first");
    let salt = base64_decode_salt(&server_first);
    let good = client_final(
        "correct horse battery staple",
        &salt,
        4096,
        "n=alice,r=cnonce",
        &server_first,
    );
    let (server_final, known) = server.handle_client_final(&good).expect("accepted");
    assert!(known, "a subject from the file is a known user");
    assert!(
        server_final.starts_with("v="),
        "the server signature comes back"
    );

    let bad = client_final(
        "wrong password",
        &salt,
        4096,
        "n=alice,r=cnonce",
        &server_first,
    );
    assert_eq!(
        server.handle_client_final(&bad),
        Err(lattice_wire::scram::ScramError::AuthFailed),
        "another password is refused"
    );
}

fn base64_decode_salt(server_first: &str) -> Vec<u8> {
    let s = server_first
        .split_once(",s=")
        .expect("s=")
        .1
        .split_once(",i=")
        .expect("i=")
        .0;
    lattice_wire::crypto::base64_decode(s).expect("salt is base64")
}

/// The whole file, byte for byte: header, one table per subject in key
/// order, the verifier string.
#[test]
fn the_file_text_is_a_pure_function_of_its_content() {
    let mut file = SecretsFile::default();
    file.set_password("alice", "correct horse battery staple", &[0x0A; 16])
        .expect("set");
    file.set_password("agent_7", "another", &[0x0B; 16])
        .expect("set");
    let text = file.to_text().expect("serializes");
    assert_eq!(
        text,
        format!(
            "# LatticeDB secrets (SPEC-02 §12.15): SCRAM verifiers, one table per subject.\n\
             # Mode 0600. Replaced atomically by `latticedb-cli user`; never edited by hand.\n\
             \n\
             [subjects.agent_7]\n\
             scram_sha_256 = \"{}\"\n\
             \n\
             [subjects.alice]\n\
             scram_sha_256 = \"{GOLDEN}\"\n",
            lattice_wire::secrets::format_verifier(file.verifier("agent_7").expect("present")),
        )
    );
    let parsed = SecretsFile::parse(&text).expect("parses back");
    assert_eq!(parsed, file);
    assert_eq!(parsed.names(), ["agent_7", "alice"]);

    let twice = SecretsFile::parse(&file.to_text().expect("serializes")).expect("parses");
    assert_eq!(
        twice.to_text().expect("serializes"),
        text,
        "equal content, equal bytes"
    );
}

/// Save replaces the file atomically at mode 0600, the directory gets no
/// leftover temporary, and load reads it back.
#[test]
fn save_then_load_round_trips_at_mode_0600() {
    if std::fs::read_to_string("/proc/self/status")
        .is_ok_and(|s| s.lines().any(|l| l.starts_with("Uid:\t0\t")))
    {
        eprintln!("skipped: running as root, file modes do not restrict");
        return;
    }
    let (path, _dir) = temp_file("roundtrip");
    let mut file = SecretsFile::default();
    file.set_password("alice", "correct horse battery staple", &[0x0A; 16])
        .expect("set");
    file.save(&path).expect("save");
    assert_eq!(mode(&path), 0o600, "created private");
    let leftover = PathBuf::from(format!("{}.tmp", path.display()));
    assert!(!leftover.exists(), "the temporary is renamed away");

    let loaded = SecretsFile::load(&path).expect("loads");
    assert_eq!(loaded, file);

    file.set_password("bob", "b", &[0x0C; 16]).expect("set");
    file.save(&path).expect("save again");
    assert_eq!(mode(&path), 0o600, "replaced private too");
    assert_eq!(
        SecretsFile::load(&path).expect("loads").names(),
        ["alice", "bob"]
    );
    std::fs::remove_file(&path).expect("cleanup");
}

/// A secrets file readable by group or other is refused by name.
#[test]
fn a_file_readable_by_others_is_refused() {
    if std::fs::read_to_string("/proc/self/status")
        .is_ok_and(|s| s.lines().any(|l| l.starts_with("Uid:\t0\t")))
    {
        eprintln!("skipped: running as root, file modes do not restrict");
        return;
    }
    let (path, _dir) = temp_file("open");
    std::fs::write(&path, "").expect("file");
    let mut perms = std::fs::metadata(&path).expect("meta").permissions();
    use std::os::unix::fs::PermissionsExt;
    perms.set_mode(0o644);
    std::fs::set_permissions(&path, perms).expect("chmod");
    let err = SecretsFile::load(&path).expect_err("too open");
    assert_eq!(
        err,
        SecretsError::TooOpen {
            path: path.clone(),
            mode: 0o644
        }
    );
    assert!(
        err.to_string().contains("must be 0600"),
        "the message says what to do: {err}"
    );
    std::fs::remove_file(&path).expect("cleanup");
}

/// Every way a verifier can be wrong is refused, naming the subject and the
/// field — and never a byte of the keys.
#[test]
fn malformed_verifiers_are_refused_by_subject_and_field() {
    let good = format!("[subjects.alice]\nscram_sha_256 = \"{GOLDEN}\"\n");
    assert!(SecretsFile::parse(&good).is_ok());

    let cases: [(&str, String, &str); 9] = [
        (
            "scheme",
            GOLDEN.replacen("SCRAM-SHA-256", "SCRAM-SHA-1", 1),
            "the scheme is not SCRAM-SHA-256",
        ),
        (
            "iterations",
            GOLDEN.replacen("$4096:", "$4097:", 1),
            "iterations are not RFC 7677's 4096",
        ),
        (
            "no separators",
            GOLDEN.replace(['$', ':'], ""),
            "no `$` after the scheme",
        ),
        (
            "salt not base64",
            GOLDEN.replacen("CgoKCgoKCgoKCgoKCgoKCg==", "not*base64", 1),
            "the salt is not base64",
        ),
        (
            "stored key short",
            GOLDEN.replacen("$3loHc1P0XkDCuwipRBWwASOEI3mv5QjDtKUxstEGBos=", "$AAAA", 1),
            "StoredKey is not 32 bytes",
        ),
        (
            "server key not base64",
            GOLDEN.replacen(":gKVZm4orXDdHmh0NS4JcFzXg0ULLGgiOsxqGoiHco/s=", ":##", 1),
            "ServerKey is not base64",
        ),
        (
            "keys not separated",
            GOLDEN.replace(
                ":gKVZm4orXDdHmh0NS4JcFzXg0ULLGgiOsxqGoiHco/s=",
                "gKVZm4orXDdHmh0NS4JcFzXg0ULLGgiOsxqGoiHco/s=",
            ),
            "StoredKey and ServerKey are not `:`-separated",
        ),
        (
            "unknown field",
            "[subjects.alice]\nscram_sha_256 = \"x\"\npassword = \"x\"\n".to_string(),
            "unknown field `password`",
        ),
        (
            "empty subject",
            "[subjects.\"\"].scram_sha_256 = \"x\"\n".to_string(),
            "TOML parse error",
        ),
    ];
    for (label, text, want) in cases {
        let text = if label.ends_with("field") || label == "empty subject" {
            text
        } else {
            format!("[subjects.alice]\nscram_sha_256 = \"{text}\"\n")
        };
        let err = SecretsFile::parse(&text).expect_err(label);
        let shown = err.to_string();
        assert!(shown.contains(want), "{label}: {shown}");
        if !matches!(err, SecretsError::Parse { .. }) {
            assert!(
                shown.contains("alice"),
                "{label} names the subject: {shown}"
            );
        }
        assert!(
            !shown.contains("3loHc1P0") && !shown.contains("gKVZm4or"),
            "{label}: never a byte of the keys: {shown}"
        );
    }
}

/// A subject's name is a key (SPEC-02 §12.48, DEC-48): a name outside the
/// SPEC-01 §2 grammar is refused where it is written and where a file is
/// read — naming the subject and what is wrong — and a key is written bare.
#[test]
fn a_subject_s_name_is_a_key() {
    let too_long = "a".repeat(65);
    let too_long = too_long.as_str();
    for (name, wrong) in [
        ("Agent", "must start with a lowercase letter"),
        ("agent-7", "invalid character '-'"),
        ("svc.alice", "invalid character '.'"),
        ("Ops Team", "must start with a lowercase letter"),
        ("bob@example", "invalid character '@'"),
        ("7eleven", "must start with a lowercase letter"),
        ("", "must not be empty"),
        (too_long, "exceeds cap"),
    ] {
        let err = SecretsFile::default()
            .set_password(name, "pw", &[0x01; 16])
            .expect_err("refused where it is written");
        let shown = err.to_string();
        assert!(
            shown.contains(name) && shown.contains(wrong),
            "{name}: {shown}"
        );
        assert!(
            shown.contains("not a key (SPEC-01 §2)"),
            "{name}: the grammar is named: {shown}"
        );
        // Read back from a file that was edited by hand: refused as well.
        let verifier = "SCRAM-SHA-256$4096:AAAAAAAAAAAAAAAAAAAAAA==$b64:OK";
        let text = format!("[subjects.\"{name}\"]\nscram_sha_256 = \"{verifier}\"\n");
        let err = SecretsFile::parse(&text).expect_err("refused where it is read");
        let shown = err.to_string();
        assert!(
            shown.contains(name) && shown.contains(wrong),
            "{name}: {shown}"
        );
    }
    let mut file = SecretsFile::default();
    for name in ["agent_7", "svc_alice", "alice", "u1", "timer"] {
        file.set_password(name, "pw", &[0x01; 16])
            .expect("a key is taken");
    }
    let text = file.to_text().expect("serializes");
    assert!(
        !text.contains("[subjects.\""),
        "a key is a bare TOML key: {text}"
    );
    for name in ["agent_7", "alice", "svc_alice", "timer", "u1"] {
        assert!(
            text.contains(&format!("[subjects.{name}]")),
            "{name}: {text}"
        );
    }
    let back = SecretsFile::parse(&text).expect("parses");
    assert_eq!(back, file);
    assert_eq!(
        back.names(),
        ["agent_7", "alice", "svc_alice", "timer", "u1"]
    );
}

/// An absent file is a host without subjects.
#[test]
fn an_absent_file_loads_empty() {
    let (path, _dir) = temp_file("absent");
    let _ = std::fs::remove_file(&path);
    let mut file = SecretsFile::load(&path).expect("loads");
    assert!(file.is_empty());
    assert!(file.names().is_empty());
    assert!(!file.remove("nobody"));
    assert!(file.verifier("nobody").is_none());
}

/// Every password gets a fresh 16-byte salt.
#[test]
fn a_fresh_salt_is_16_random_bytes() {
    let a = random_salt().expect("salt");
    let b = random_salt().expect("salt");
    assert_eq!(a.len(), 16);
    assert_ne!(a, b, "never the same salt twice");
    let mut file = SecretsFile::default();
    file.set_password("alice", "pw", &random_salt().expect("salt"))
        .expect("set");
    file.set_password("bob", "pw", &random_salt().expect("salt"))
        .expect("set");
    assert_ne!(
        file.verifier("alice").expect("present").salt,
        file.verifier("bob").expect("present").salt,
        "the same password, two salts"
    );
    assert!(
        file.set_password("", "pw", &[1; 16]).is_err(),
        "an empty name is refused"
    );
    assert!(
        file.set_password("x", "pw", &[]).is_err(),
        "an empty salt is refused"
    );
    assert!(file.remove("alice"), "removed");
    assert!(!file.contains("alice"));
}
