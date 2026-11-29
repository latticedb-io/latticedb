//! SQ-23: the journal record limit is enforced on WRITE. Before this, a record
//! over the limit was written and then treated as damage at the next open —
//! silent data loss. The format constant is the ceiling; a host may lower it.

use lattice_storage::journal::{
    JournalError, JournalWriter, MAX_RECORD_BYTES, RECORD_OVERHEAD_BYTES, RecordKind,
};

#[test]
fn a_record_over_the_limit_is_refused_before_any_byte_reaches_the_segment() {
    let dir = std::env::temp_dir().join(format!("latticedb-rlimit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut journal = JournalWriter::create(&dir, 1 << 30).expect("create");
    journal
        .limit_record_bytes(4 * 1024)
        .expect("lower the limit");
    assert_eq!(journal.max_record_bytes(), 4 * 1024);

    // 4 KiB of payload + 25 bytes of framing is over; 4 KiB - 25 is not.
    let over = vec![7u8; 4 * 1024];
    journal.begin_txn(1).expect("begin");
    match journal.append(1, RecordKind::RowAppendBatch, &over) {
        Err(JournalError::FrameTooLarge { len, max }) => {
            assert_eq!(len, RECORD_OVERHEAD_BYTES + 4 * 1024_u64);
            assert_eq!(max, 4 * 1024);
        }
        other => panic!("expected FrameTooLarge, got {other:?}"),
    }
    let fits = vec![7u8; 4 * 1024 - RECORD_OVERHEAD_BYTES as usize];
    journal
        .append(1, RecordKind::RowAppendBatch, &fits)
        .expect("fits exactly");
    journal.commit_txn(1).expect("commit");
    journal.sync().expect("sync");

    // Nothing of the refused record is on disk: exactly BEGIN + record + COMMIT.
    let mut records = 0usize;
    let info = lattice_storage::journal::recover(&dir, |_| {}).expect("recovers");
    let segment = std::fs::read_dir(&dir)
        .expect("dir")
        .next()
        .expect("entry")
        .expect("entry")
        .path();
    let bytes = std::fs::read(segment).expect("segment");
    let mut off = 0usize;
    while off < bytes.len() {
        records += 1;
        let len = u32::from_le_bytes(bytes[off..off + 4].try_into().expect("4")) as usize;
        off += 8 + len;
    }
    assert_eq!(records, 3);
    assert_eq!(info.last_lsn, 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_limit_cannot_exceed_the_format_constant_and_defaults_to_it() {
    let dir = std::env::temp_dir().join(format!("latticedb-rlimit2-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut journal = JournalWriter::create(&dir, 1 << 30).expect("create");
    assert_eq!(journal.max_record_bytes(), MAX_RECORD_BYTES);
    assert!(matches!(
        journal.limit_record_bytes(MAX_RECORD_BYTES + 1),
        Err(JournalError::LimitAboveFormat { max }) if max == MAX_RECORD_BYTES + 1
    ));
    assert!(matches!(
        journal.limit_record_bytes(0),
        Err(JournalError::LimitAboveFormat { max: 0 })
    ));
    assert!(journal.limit_record_bytes(MAX_RECORD_BYTES).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}
