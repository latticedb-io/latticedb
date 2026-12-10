"""T-525 (the shared scratch directory) mutants: `tests/src/scratch.rs`.

Not mutated, and why:
  - the fork guard (`std::process::id() != self.owner`): a forked child's
    copy removing nothing is shown by no test — a fork needs a binary of
    its own (`lattice-tx`'s `forked_child`);
  - the zombie state in `child_name`: equivalent — a zombie holds nothing
    either way; the check only saves reading it;
  - this run's id (`RandomState`): the operating system's randomness; no
    test shows two processes differing without launching them;
  - the `NotFound` arms of `/proc` reads: a process vanishing mid-scan.
"""

T = ["cargo", "test", "-p", "latticedb-tests"]

SC = "tests/src/scratch.rs"

MUTANTS = [
    ("C01", SC, "        if std::thread::panicking() {", "        if false {", T),
    ("C02", SC, "        for path in &also {", "        for path in &also[..0] {", T),
    ("C03", SC, "        if dir.exists() {", "        if false {", T),
    ("C04", SC, "    std::mem::forget(held);", "    drop(held);", T),
    ("C05", SC, "|link: &Path| std::fs::read_link(link).is_ok_and(|target| target.starts_with(dir));", "|link: &Path| std::fs::read_link(link).is_ok_and(|target| target == dir);", T),
    ("C06", SC, "            && target.starts_with(dir)", "            && false", T),
    ("C07", SC, "        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),", "        Err(e) if false => Ok(()),", T),
    ("C08", SC, "        Ok(Some(who)) => {", "        Ok(Some(_who)) => {\n            if true {\n                return Ok(());\n            }\n            let who = _who;", T),
    ("C09", SC, "        let made = if create {", "        let made = if false {", T),
    ("C10", SC, "        !label.is_empty() && !label.contains('/'),", "        !label.is_empty(),", T),
]
