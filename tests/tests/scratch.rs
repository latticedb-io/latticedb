//! A scratch directory's life (TASKS.md T-525; `latticedb_tests::scratch`):
//! removed when the test that owns it passes, kept when it fails, and a
//! removal that cannot be made says what holds the directory.

use latticedb_tests::scratch::{Scratch, release};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

fn root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .is_ok_and(|s| s.lines().any(|l| l.starts_with("Uid:\t0\t")))
}

/// A directory a passing test leaves is gone; a failing test's is still
/// there, with what it left.
#[test]
fn a_passing_test_s_directory_goes_and_a_failing_test_s_stays() {
    let kept = {
        let scratch = Scratch::made("scratch-life");
        std::fs::write(scratch.join("left"), b"by the test").expect("a file");
        let path = scratch.path().to_path_buf();
        assert!(path.is_dir());
        path
    };
    assert!(
        !kept.exists(),
        "removed when the test passed: {}",
        kept.display()
    );

    let failed = Arc::new(Mutex::new(None::<PathBuf>));
    let into = Arc::clone(&failed);
    let unwound = std::panic::catch_unwind(move || {
        let scratch = Scratch::made("scratch-life");
        std::fs::write(scratch.join("left"), b"by the failing test").expect("a file");
        *into.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(scratch.path().to_path_buf());
        panic!("the test fails");
    });
    assert!(unwound.is_err(), "the test failed");
    let failed = failed
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
        .expect("the scratch was made");
    assert!(
        failed.is_dir(),
        "kept when the test failed: {}",
        failed.display()
    );
    assert_eq!(
        std::fs::read_to_string(failed.join("left")).expect("what it left"),
        "by the failing test",
        "what the failing test left is there to inspect"
    );
    std::fs::remove_dir_all(&failed).expect("inspected, then removed by hand");
}

/// Clones share one directory: it goes when the last of them is dropped,
/// and not before.
#[test]
fn clones_share_one_directory_until_the_last_is_dropped() {
    let one = Scratch::made("scratch-shared");
    let two = one.clone();
    let path = one.path().to_path_buf();
    assert_eq!(one, two, "one directory");
    drop(one);
    assert!(path.is_dir(), "still held by the other");
    drop(two);
    assert!(!path.exists());
}

/// A directory that was never made is released cleanly: there is nothing
/// to remove.
#[test]
fn a_directory_that_was_never_made_releases_cleanly() {
    let base = Scratch::made("scratch-unmade");
    let path = base.join("never");
    release(&path).expect("nothing to remove");
    let absent = Scratch::new("scratch-absent");
    assert!(!absent.exists());
    drop(absent);
}

/// A child that still holds the directory — here with its working
/// directory — is named, and the directory is kept; once the child is
/// gone the directory goes.
#[test]
fn a_child_still_holding_the_directory_is_named() {
    let scratch = Scratch::made("scratch-child");
    let mut child = Command::new("sleep")
        .arg("30")
        .current_dir(scratch.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("`sleep` spawns");
    let said = release(scratch.path()).expect_err("a child holds it");
    assert!(
        said.contains(&format!("process {} (`sleep`)", child.id()))
            && said.contains("still holds it")
            && said.contains(&scratch.path().display().to_string()),
        "{said}"
    );
    assert!(scratch.is_dir(), "kept while the child holds it");
    child.kill().expect("the child is stopped");
    child.wait().expect("the child is reaped");
    release(scratch.path()).expect("nothing holds it now");
    assert!(!scratch.exists());

    // The same through an open descriptor.
    let scratch = Scratch::made("scratch-child");
    let held = std::fs::File::create(scratch.join("held")).expect("a file");
    let mut child = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::from(held))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("`sleep` spawns");
    let said = release(scratch.path()).expect_err("a child holds it");
    assert!(
        said.contains("an open descriptor") && said.contains(&child.id().to_string()),
        "{said}"
    );
    child.kill().expect("the child is stopped");
    child.wait().expect("the child is reaped");
    release(scratch.path()).expect("nothing holds it now");
}

/// Lock a scratch directory against its own removal: a directory inside
/// it that denies writing, so a file in that one cannot be unlinked.
fn lock(scratch: &Scratch) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let locked = scratch.join("locked");
    std::fs::create_dir(&locked).expect("a directory");
    std::fs::write(locked.join("inside"), b"kept").expect("a file");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500))
        .expect("no writing into it");
    locked
}

fn unlock(locked: &Path) {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::set_permissions(locked, std::fs::Permissions::from_mode(0o700)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => panic!("{}: {e}", locked.display()),
    }
}

/// A directory that cannot be removed is not removed quietly: `release`
/// says so, and a passing test whose directory cannot be removed fails
/// with that said. (As root nothing is denied, and the removal is made.)
#[test]
fn a_removal_that_cannot_be_made_is_never_quiet() {
    let scratch = Scratch::made("scratch-locked");
    let locked = lock(&scratch);
    match release(scratch.path()) {
        Ok(()) if root() => {}
        Err(said) => {
            assert!(
                said.contains("not removed")
                    && said.contains(&scratch.path().display().to_string()),
                "{said}"
            );
            assert!(scratch.is_dir(), "still there");
            unlock(&locked);
            release(scratch.path()).expect("unlocked, it goes");
        }
        Ok(()) => panic!("as another user the removal is denied"),
    }

    // Through a passing test's own drop: the test fails, and says it.
    let left = Arc::new(Mutex::new(None::<PathBuf>));
    let into = Arc::clone(&left);
    let said = std::panic::catch_unwind(move || {
        let scratch = Scratch::made("scratch-locked");
        lock(&scratch);
        *into.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(scratch.path().to_path_buf());
    });
    let kept = left
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    match said {
        Err(payload) => {
            let said = payload
                .downcast_ref::<String>()
                .map_or_else(|| "another panic".into(), Clone::clone);
            assert!(
                said.contains("not removed"),
                "the test fails with it said: {said}"
            );
        }
        Ok(()) if root() => {}
        Ok(()) => panic!("a passing test whose directory cannot be removed must fail"),
    }
    // What the failed test left: unlocked by hand, removed by hand.
    if let Some(kept) = kept {
        unlock(&kept.join("locked"));
        release(&kept).expect("removed by hand");
    }
}
