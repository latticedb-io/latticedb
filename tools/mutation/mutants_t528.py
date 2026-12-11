"""DEC-55 + ED-95 mutants (TASKS.md T-528): a decision is not a writer, and a
refusal ends only the refusing session's own explicit txn.

D — `lattice_tx::kernel`: `unit_changes_state` and its live + replay gates on
    `write_seq`.
P — `lattice_tx::kernel`: ED-95 (P2) — `Verdict::Deny` leaves another session's
    open txn alone, and `end_failed_txn` drops and counts only the owning one.
"""

KA = ["cargo", "test", "-p", "lattice-tx", "--test", "kernel_authz"]
TE = ["cargo", "test", "-p", "lattice-tx", "--test", "txn_ended"]

KS = "crates/lattice-tx/src/kernel.rs"

MUTANTS = [
    (
        "D01",
        KS,
        "fn unit_changes_state<'a>(\n    records: impl IntoIterator<Item = &'a Record>,\n    due_timers: usize,\n) -> bool {\n    if due_timers > 0 {\n        return true;\n    }\n    records.into_iter().any(|rec| {\n        !matches!(\n            rec.data,\n            RecordData::Authz { .. } | RecordData::AdvanceTime { .. }\n        )\n    })\n}",
        "fn unit_changes_state<'a>(\n    _records: impl IntoIterator<Item = &'a Record>,\n    _due_timers: usize,\n) -> bool {\n    true\n}",
        KA,
    ),
    (
        "D02",
        KS,
        "fn unit_changes_state<'a>(\n    records: impl IntoIterator<Item = &'a Record>,\n    due_timers: usize,\n) -> bool {\n    if due_timers > 0 {\n        return true;\n    }\n    records.into_iter().any(|rec| {\n        !matches!(\n            rec.data,\n            RecordData::Authz { .. } | RecordData::AdvanceTime { .. }\n        )\n    })\n}",
        "fn unit_changes_state<'a>(\n    _records: impl IntoIterator<Item = &'a Record>,\n    _due_timers: usize,\n) -> bool {\n    false\n}",
        KA,
    ),
    (
        "D03",
        KS,
        "        if unit_changes_state(&records, due_timers) {\n            self.state.write_seq += 1;\n        }",
        "        if true || unit_changes_state(&records, due_timers) {\n            self.state.write_seq += 1;\n        }",
        KA,
    ),
    (
        "D04",
        KS,
        "        if unit_changes_state(&records, due_timers) {\n            self.state.write_seq += 1;\n        }",
        "        if false && unit_changes_state(&records, due_timers) {\n            self.state.write_seq += 1;\n        }",
        KA,
    ),
    (
        "D05",
        KS,
        "        if unit_changes_state(decoded.iter().map(|(rec, _)| rec), due_timers) {\n            state.write_seq += 1;\n        }",
        "        state.write_seq += 1;",
        KA,
    ),
    (
        "D06",
        KS,
        "        if unit_changes_state(decoded.iter().map(|(rec, _)| rec), due_timers) {\n            state.write_seq += 1;\n        }",
        "        if false && unit_changes_state(decoded.iter().map(|(rec, _)| rec), due_timers) {\n            state.write_seq += 1;\n        }",
        KA,
    ),
    (
        "P01",
        KS,
        "            Verdict::Deny(err, record) => {\n                self.commit_unit(vec![record])",
        "            Verdict::Deny(err, record) => {\n                self.txn = None;\n                self.commit_unit(vec![record])",
        KA,
    ),
    (
        "P02",
        KS,
        "        if self.in_txn(session)\n            && let Some(open) = self.txn.take()\n        {",
        "        if false && self.in_txn(session)\n            && let Some(open) = self.txn.take()\n        {",
        TE,
    ),
    (
        "P03",
        KS,
        "        if self.in_txn(session)\n            && let Some(open) = self.txn.take()\n        {\n            for kind in open.joined {\n                self.metrics.count(kind, Outcome::RolledBack);\n            }\n        }",
        "        if self.in_txn(session)\n            && let Some(_open) = self.txn.take()\n        {}",
        KA,
    ),
]
