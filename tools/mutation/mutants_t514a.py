"""T-514, step 0 (DEC-50) mutants: a database belongs to the process that
opened it; the holder names itself in `LOCK`.

X — the kernel's process check at each entry, the identity's comparison, the
    holder's name in `LOCK`, the parser of `/proc/self/stat`.

Not mutated, said here: `read` delegates to `read_as`, which is checked (a
check of its own would be redundant, and its mutant equivalent);
`authorize_watch` carries the same one-line check as the entries probed and
has no probe of its own (a `NodeId` is not at hand without a write).
"""

FORK = ["cargo", "test", "-p", "lattice-tx", "--test", "forked_child"]
SW = ["cargo", "test", "-p", "lattice-tx", "--test", "single_writer"]
LIB = ["cargo", "test", "-p", "lattice-tx", "--lib", "process::"]

KT = "crates/lattice-tx/src/kernel.rs"
PR = "crates/lattice-tx/src/process.rs"

MUTANTS = [
    ("X01", KT, "        if now == self.owner {", "        if true {", FORK),
    ("X02", KT, "        self.check_owner()?;\n        self.txn = None;", "        self.txn = None;", FORK),
    ("X03", KT, '        self.check_owner()?;\n        let report = self.run_checkpoint("explicit")?;', '        let report = self.run_checkpoint("explicit")?;', FORK),
    ("X04", KT, "        self.check_owner()?;\n        backup::check_destination(to)", "        backup::check_destination(to)", FORK),
    ("X05", KT, "        self.owner_or_internal()?;\n        use crate::state::Verdict;", "        use crate::state::Verdict;", FORK),
    ("X06", KT, "        self.owner_or_internal()?;\n        let kind = OpKind::of(cmd);", "        let kind = OpKind::of(cmd);", FORK),
    ("X07", KT, "        self.owner_or_internal()?;\n        let begun = self.begin_txn_inner(session);", "        let begun = self.begin_txn_inner(session);", FORK),
    ("X08", KT, "        self.owner_or_internal()?;\n        let committed = self.commit_txn_inner(session);", "        let committed = self.commit_txn_inner(session);", FORK),
    ("X09", KT, "    pub fn rollback_txn(&mut self, session: u64) -> Result<(), KernelError> {\n        self.owner_or_internal()?;", "    pub fn rollback_txn(&mut self, session: u64) -> Result<(), KernelError> {", FORK),
    ("X10", KT, "        self.owner_or_internal()?;\n        let kind = match read {", "        let kind = match read {", FORK),
    ("X11", KT, "    pub fn rebuild_indices(&mut self) -> Result<(), KernelError> {\n        self.owner_or_internal()?;", "    pub fn rebuild_indices(&mut self) -> Result<(), KernelError> {", FORK),
    ("X12", KT, '            let holder = format!("{}\\n", std::process::id());', '            let holder = format!("1\\n");', SW),
    ("X13", KT, "            held_by: holder_of(dir),", "            held_by: None,", SW),
    ("X14", KT, "    text.trim().parse::<u32>().ok()", "    text.trim().parse::<u32>().ok().or(Some(1))", SW),
    ("X15", PR, "        .nth(19)", "        .nth(18)", LIB),
]
