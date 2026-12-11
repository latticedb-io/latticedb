"""DEC-53 mutants (TASKS.md T-526): a failed explicit txn stays ended, in the
kernel, until the session ends it by name.

K — `lattice_tx::kernel`: the latch asked, set, keyed, and ended by COMMIT,
    by ROLLBACK and by a frame the host could not read; its words.
L — `latticedb::serve`: the wire names the request, and nothing else.

Not mutated, and why:
  - the release of a failed txn when the LISTENER STOPS (`serve.rs`, the
    loop over the sessions): at a stop every live connection is finalized
    as well, and both release the same sessions — no test can tell which
    one did; the release when a SESSION ends is mutated (L06).
"""

KE = ["cargo", "test", "-p", "lattice-tx", "--test", "txn_ended"]
WS = ["cargo", "test", "-p", "latticedb", "--test", "wpt_sockets"]

KS = "crates/lattice-tx/src/kernel.rs"
SV = "crates/latticedb/src/serve.rs"

MUTANTS = [
    ("K01", KS, "        if let Some(failed) = self.txns_ended.get(&session) {\n            self.metrics.count(kind, Outcome::Refused);", "        if let Some(failed) = self.txns_ended.get(&session).filter(|_| false) {\n            self.metrics.count(kind, Outcome::Refused);", KE),
    ("K02", KS, "        if in_txn && reply.is_err() {\n            self.end_failed_txn(", "        if false && in_txn && reply.is_err() {\n            self.end_failed_txn(", KE),
    ("K03", KS, "        self.txns_ended.insert(session, what);", "        self.txns_ended.insert(session.wrapping_add(1), what);", KE),
    ("K04", KS, "        if let Some(failed) = self.txns_ended.get(&session) {\n            return Err(ended_refusal(failed, ENDS_BEFORE_ANOTHER_COMMAND));\n        }\n        match &self.txn {", "        if let Some(failed) = self.txns_ended.get(&session).filter(|_| false) {\n            return Err(ended_refusal(failed, ENDS_BEFORE_ANOTHER_COMMAND));\n        }\n        match &self.txn {", KE),
    ("K05", KS, "        if let Some(failed) = self.txns_ended.remove(&session) {\n            return Err(ended_refusal(&failed, NOTHING_WAS_COMMITTED));", "        if let Some(failed) = self.txns_ended.get(&session).cloned() {\n            return Err(ended_refusal(&failed, NOTHING_WAS_COMMITTED));", KE),
    ("K06", KS, "            return Err(ended_refusal(&failed, NOTHING_WAS_COMMITTED));", "            return Err(ended_refusal(&failed, ENDS_BEFORE_ANOTHER_COMMAND));", KE),
    ("K07", KS, "        if self.txns_ended.remove(&session).is_some() {", "        if self.txns_ended.get(&session).is_some() {", KE),
    ("K08", KS, "        if self.in_txn(session) {\n            self.end_failed_txn(session, what.to_string());", "        if false && self.in_txn(session) {\n            self.end_failed_txn(session, what.to_string());", KE),
    ("K09", KS, "        if self.in_txn(session)\n            && let Some(open) = self.txn.take()\n        {\n            for kind in open.joined {", "        if false && self.in_txn(session)\n            && let Some(open) = self.txn.take()\n        {\n            for kind in open.joined {", KE),
    ("K10", KS, "    KernelError::new(codes::NO_OPEN_TXN, TXN_ABORTED, format!(\"{what} {then}\"))", "    KernelError::new(codes::TXN_NESTED, TXN_ABORTED, format!(\"{what} {then}\"))", KE),
    ("K11", KS, "            self.end_failed_txn(session, format!(\"a failed {}\", kind.name()));", "            self.end_failed_txn(session, \"a failed something\".to_string());", KE),
    ("K12", KS, "pub const TXN_ABORTED: &str = \"txn aborted\";", "pub const TXN_ABORTED: &str = \"txn was aborted\";", WS),
    ("K13", KS, "        let failed = self.txns_ended.get(&session)?;\n        Some(ended_refusal(failed, ENDS_BEFORE_ANOTHER_COMMAND))", "        let failed = self.txns_ended.get(&session)?;\n        Some(ended_refusal(failed, NOTHING_WAS_COMMITTED))", KE),
    ("L01", SV, "\"request {failed} aborted the txn; TXN_ROLLBACK or TXN_COMMIT ends it — this command was not run\"", "\"request {request_id} aborted the txn; TXN_ROLLBACK or TXN_COMMIT ends it — this command was not run\"", WS),
    ("L02", SV, "                    s.txn_aborted = Some(request_id);", "                    s.txn_aborted = Some(0);", WS),
    ("L03", SV, "                let outcome = outcome.map_err(|e| naming(e, true));", "                let outcome = outcome.map_err(|e| naming(e, false));", WS),
    ("L04", SV, "                    Some(refused) => Err(refused),\n                    None => decode_command(frame_type, &payload).inspect_err(", "                    Some(_) => decode_command(frame_type, &payload),\n                    None => decode_command(frame_type, &payload).inspect_err(", WS),
    ("L05", SV, "                        let _ = kernel.fail_txn(\n                            session,", "                        let _ = kernel.fail_txn(\n                            session.wrapping_add(1),", WS),
    ("L06", SV, "    if kernel.in_txn(session) || kernel.txn_ended(session).is_some() {\n        let _ = kernel.rollback_txn(session);\n    }\n    // The session's cursors go with it", "    if kernel.in_txn(session) {\n        let _ = kernel.rollback_txn(session);\n    }\n    // The session's cursors go with it", WS),
    ("L07", SV, "                if !was_ended\n", "                if true\n", WS),
]
