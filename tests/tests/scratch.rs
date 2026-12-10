//! A scratch directory's life (TASKS.md T-525; `latticedb_tests::scratch`):
//! removed when the test that owns it passes, kept when it fails, and a
//! removal that cannot be made says what holds the directory.

use latticedb_tests::scratch::{Scratch, outlives, release, sweep};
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

/// A directory is never taken from under what this process made in it: a
/// guard dropped while a file of it is still open fails the test by name,
/// and the directory stays — until the file is dropped, then it goes.
#[test]
fn a_directory_is_never_taken_from_under_a_live_descriptor() {
    let scratch = Scratch::made("scratch-live");
    let open = std::fs::File::create(scratch.join("journal")).expect("a file");
    let said = release(scratch.path()).expect_err("still in use");
    assert!(
        said.contains("this process itself still holds a descriptor")
            && said.contains("return it with what it made")
            && said.contains(&scratch.path().display().to_string()),
        "{said}"
    );
    assert!(scratch.is_dir(), "kept");
    drop(open);
    release(scratch.path()).expect("nothing of it is open now");
    assert!(!scratch.exists());
}

/// The order that bites: a `let`'s bindings drop in reverse, a tuple's
/// fields in order. So what is made in a scratch must be bound AFTER it in
/// one `let` — then it is gone before the scratch releases the directory;
/// bound before it, the directory is kept and the test fails by name.
#[test]
fn what_a_scratch_made_is_bound_after_it() {
    fn made() -> (Scratch, std::fs::File) {
        let scratch = Scratch::made("scratch-order");
        let open = std::fs::File::create(scratch.join("open")).expect("a file");
        (scratch, open)
    }
    // A helper hands the scratch back first: bind it first, and what it
    // made is gone before it — the directory goes.
    let (dir, open) = made();
    let path = dir.path().to_path_buf();
    drop(open);
    drop(dir);
    assert!(!path.exists(), "released once nothing of it is open");

    // The other way round — the file bound before the scratch — the
    // directory is kept and the failure says why.
    let kept = Arc::new(Mutex::new(None::<PathBuf>));
    let into = Arc::clone(&kept);
    let said = std::panic::catch_unwind(move || {
        let (_open, dir) = {
            let (scratch, open) = made();
            (open, scratch)
        };
        *into.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(dir.path().to_path_buf());
        assert!(dir.is_dir());
    });
    let said = match said {
        Err(payload) => payload
            .downcast_ref::<String>()
            .map_or_else(|| "another panic".into(), Clone::clone),
        Ok(()) => panic!("the directory was taken from under the open file"),
    };
    assert!(
        said.contains("this process itself still holds a descriptor under it"),
        "{said}"
    );
    let kept = kept
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
        .expect("the scratch was made");
    release(&kept).expect("nothing of it is open now: it goes");
}

/// A directory handed over — to the process-wide log writer, say — is not
/// released by the test that made it, however long its file stays open:
/// it is swept when the process ends, and only by the process that took it.
#[test]
fn a_handed_over_directory_is_swept_when_the_process_ends() {
    let (path, open) = {
        let scratch = Scratch::made("scratch-handed-over");
        let open = std::fs::File::create(scratch.join("latticedb.log")).expect("the log");
        let path = scratch.path().to_path_buf();
        outlives(scratch);
        (path, open)
    };
    open.metadata().expect("its file is still open");
    assert!(path.is_dir(), "not released with the test");
    drop(open);
    sweep();
    assert!(!path.exists(), "swept");
    sweep();
}

/// A Host's run directory is never inside its data, so a test puts it
/// beside the scratch: said so, it goes with the scratch.
#[test]
fn a_directory_beside_the_scratch_goes_with_it() {
    let scratch = Scratch::made("scratch-beside");
    let run = PathBuf::from(format!("{}.run", scratch.path().display()));
    std::fs::create_dir_all(&run).expect("the run directory");
    scratch.also_removes(run.clone());
    let path = scratch.path().to_path_buf();
    assert!(run.is_dir());
    drop(scratch);
    assert!(!run.exists(), "gone with it");
    assert!(!path.exists());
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

    // A child that ended and was not reaped yet holds nothing: it is not
    // named, and the directory goes.
    let mut gone = Command::new("true").spawn().expect("`true` spawns");
    let by = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while gone.try_wait().expect("the child").is_none() {
        assert!(std::time::Instant::now() < by, "`true` ends");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    release(scratch.path()).expect("nothing holds it now: an unreaped child is not a holder");
    gone.wait().expect("reaped all the same");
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
