"""DEC-56 + ED-96 mutants (TASKS.md T-529): a quiet ADVANCE_TIME tick that pops
zero timers is not a writer, live and replay alike; an untouched open scratch
follows a quiet tick while a staged scratch keeps its planning instant; and
plan_create_node checks parent existence before indexing graph_of.

T — `lattice_tx::{state,kernel}`: due_timers propagation, unit_changes_state,
    open scratch clock discipline, and replay parity.
E — `lattice_tx::state`: ED-96 parent existence check before `graph_of(p)`.
"""

KS_TEST = ["cargo", "test", "-p", "lattice-tx", "--test", "kernel_semantics"]
KW_TEST = ["cargo", "test", "-p", "lattice-tx", "--test", "kernel_write_path"]

KN = "crates/lattice-tx/src/kernel.rs"
ST = "crates/lattice-tx/src/state.rs"

MUTANTS = [
    (
        "T01",
        ST,
        "                return Ok(due_count);",
        "                let _ = due_count;\n                return Ok(0);",
        KS_TEST,
    ),
    (
        "T02",
        KN,
        "    for (rec, lsn) in records.iter().zip(lsns) {\n        due_timers += state.apply(rec, *lsn)?;\n    }",
        "    for (rec, lsn) in records.iter().zip(lsns) {\n        let _ = state.apply(rec, *lsn)?;\n    }",
        KS_TEST,
    ),
    (
        "T03",
        KN,
        "    if due_timers > 0 {\n        return true;\n    }",
        "    if false && due_timers > 0 {\n        return true;\n    }",
        KS_TEST,
    ),
    (
        "T04",
        KN,
        "            RecordData::Authz { .. } | RecordData::AdvanceTime { .. }",
        "            RecordData::Authz { .. }",
        KS_TEST,
    ),
    (
        "T05",
        KN,
        "        } else if let Some(to_us) = advanced_to\n            && let Some(open) = self.txn.as_mut()\n            && open.records.is_empty()\n        {\n            open.scratch.restore_logical_us(to_us);\n        }",
        "        } else if let Some(_to_us) = advanced_to {}",
        KS_TEST,
    ),
    (
        "T06",
        KN,
        "        } else if let Some(to_us) = advanced_to\n            && let Some(open) = self.txn.as_mut()\n            && open.records.is_empty()\n        {",
        "        } else if let Some(to_us) = advanced_to\n            && let Some(open) = self.txn.as_mut()\n        {",
        KS_TEST,
    ),
    (
        "T07",
        KN,
        "        if unit_changes_state(decoded.iter().map(|(rec, _)| rec), due_timers) {\n            state.write_seq += 1;\n        }",
        "        if unit_changes_state(decoded.iter().map(|(rec, _)| rec), 0) {\n            state.write_seq += 1;\n        }",
        KS_TEST,
    ),
    (
        "T08",
        KN,
        "        if unit_changes_state(decoded.iter().map(|(rec, _)| rec), due_timers) {\n            state.write_seq += 1;\n        }",
        "        state.write_seq += 1;",
        KS_TEST,
    ),
    (
        "E01",
        ST,
        "        if let Some(p) = parent {\n            // Existence before indexing (ED-96): `graph_of(p)` indexes `arrays`\n            // directly, so an out-of-range or deleted parent must fail\n            // `NOT_FOUND` first.\n            let parent_type = self.type_key_of(p)?;\n            // Composition stays inside a graph (SPEC-01 §15): a child belongs\n            // to its parent's graph, whatever graph the command names.\n            let parent_graph = self.arrays().graph_of(p).0;",
        "        if let Some(p) = parent {\n            let parent_graph = self.arrays().graph_of(p).0;\n            let parent_type = self.type_key_of(p)?;",
        KW_TEST,
    ),
]
