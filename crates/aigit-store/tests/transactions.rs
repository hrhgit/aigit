use aigit_store::{
    Database,
    Durability::{Buffered, Sync},
    Record,
};
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{self, Read, Seek, Write};
use std::process::Command;

const HEADER_BYTES: u64 = 4096;
const FOOTER: u64 = 32;

#[test]
fn snapshot_and_rollback_cover_indexes_and_event_sequence() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let db = Database::open(&path, true)?;
    let peer = Database::open(&path, false)?;
    db.write(Buffered, |tx| -> io::Result<()> {
        tx.put(b"head".to_vec(), b"v1".to_vec());
        assert_eq!(tx.next_event(), 1);
        tx.sync_events()?;
        assert_eq!(peer.get(b"head")?, None);
        let failure = tx.write(Buffered, |inner| -> io::Result<()> {
            inner.delete(b"head".to_vec());
            inner.put(b"queue".to_vec(), vec![1]);
            assert_eq!(inner.next_event(), 2);
            Err(io::Error::other("rejected condition"))
        });
        assert!(failure.is_err());
        assert!(tx.get(b"queue")?.is_none());
        assert_eq!(tx.get(b"head")?.unwrap(), b"v1");
        tx.write(Buffered, |inner| {
            assert_eq!(inner.next_event(), 2);
            inner.put(b"event".to_vec(), b"v1".to_vec());
            Ok(())
        })
    })?;
    peer.read(|reader| -> io::Result<()> {
        assert_eq!(reader.watermarks()?, (2, 0));
        db.write(Sync, |tx| -> io::Result<()> {
            tx.put(b"head".to_vec(), b"v2".to_vec());
            tx.put(b"event".to_vec(), b"v2".to_vec());
            // Force the writer to extend the file while the other handle is pinned.
            tx.put(b"payload".to_vec(), vec![77; 512 * 1024]);
            assert_eq!(tx.next_event(), 3);
            Ok(())
        })?;
        assert_eq!(reader.watermarks()?, (2, 0));
        assert_eq!(reader.get(b"head")?.unwrap(), b"v1");
        assert_eq!(reader.get(b"event")?.unwrap(), b"v1");
        assert_eq!(reader.get(b"payload")?, None);
        Ok(())
    })?;
    assert_eq!(peer.watermarks()?, (3, 3));
    assert_eq!(peer.get(b"payload")?.unwrap(), vec![77; 512 * 1024]);
    let failure = db.write(Sync, |tx| -> io::Result<()> {
        tx.delete(b"event".to_vec());
        tx.next_event();
        Err(io::Error::other("whole batch"))
    });
    assert!(failure.is_err());
    drop(db);
    drop(peer);
    let reopened = Database::open(&path, false)?;
    assert_eq!(reopened.watermarks()?, (3, 3));
    assert_eq!(reopened.get(b"event")?.unwrap(), b"v2");
    Ok(())
}

fn check_ranges(db: &Database, expected: &BTreeMap<Vec<u8>, Vec<u8>>, seed: u32) -> io::Result<()> {
    let lower = (seed % 3600).to_be_bytes();
    let upper = (seed % 3600 + 270).to_be_bytes();
    let all: Vec<Record> = expected
        .range(lower.to_vec()..upper.to_vec())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for reverse in [true, false] {
        let mut want = all.clone();
        if reverse {
            want.reverse();
        }
        for limit in [1, 17, 300] {
            let got = db.scan(lower.as_slice()..upper.as_slice(), reverse, limit)?;
            assert_eq!(got, want[..limit.min(want.len())]);
        }
    }
    Ok(())
}

#[test]
fn multi_level_splits_deletes_and_range_limits_match_btree() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let mut expected = BTreeMap::new();
    let mut seed = 19u32;
    for round in 0..90 {
        let db = Database::open(&path, true)?;
        db.write(Buffered, |tx| -> io::Result<()> {
            for _ in 0..if round == 0 { 5000 } else { 120 } {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let key = ((seed >> 10) % 4000).to_be_bytes().to_vec();
                if seed.is_multiple_of(3) {
                    tx.delete(key.clone());
                    expected.remove(&key);
                } else {
                    let value = vec![round; (seed % 13) as usize];
                    expected.insert(key.clone(), value.clone());
                    tx.put(key, value);
                }
            }
            check_ranges(tx, &expected, seed)
        })?;
        check_ranges(&db, &expected, seed)?;
    }
    let db = Database::open(&path, false)?;
    for (key, value) in &expected {
        assert_eq!(db.get(key)?.as_ref(), Some(value));
    }
    db.write(Buffered, |tx| -> io::Result<()> {
        for key in expected.keys() {
            tx.delete(key.clone());
        }
        Ok(())
    })?;
    assert!(db.scan(b""..b"\xff", false, 1)?.is_empty());
    Ok(())
}

#[test]
fn processes_assign_unique_events_and_check_the_previous_value() -> io::Result<()> {
    const WORKER: &str = "AIGIT_STORE_TEST_WORKER";
    if let Some(path) = std::env::var_os(WORKER) {
        let db = Database::open(path.as_ref(), false)?;
        for _ in 0..20 {
            db.write(Buffered, |tx| -> io::Result<()> {
                let seq = tx.next_event();
                let before = tx
                    .get(b"latest")?
                    .map(|v| u64::from_be_bytes(v.try_into().unwrap()));
                assert_eq!(before.unwrap_or(0), seq - 1);
                tx.put(
                    seq.to_be_bytes().to_vec(),
                    std::process::id().to_be_bytes().repeat(512),
                );
                tx.put(b"latest".to_vec(), seq.to_be_bytes().to_vec());
                // Rewrite one large key to cross several compaction thresholds
                // while all workers keep using their original handles.
                tx.put(b"mirror".to_vec(), seq.to_be_bytes().repeat(8192));
                Ok(())
            })?;
            db.read(|reader| -> io::Result<()> {
                let (latest, durable) = reader.watermarks()?;
                assert!(durable <= latest);
                assert_eq!(
                    reader.get(b"mirror")?.unwrap(),
                    latest.to_be_bytes().repeat(8192)
                );
                assert_eq!(reader.get(b"latest")?.unwrap(), latest.to_be_bytes());
                assert!(reader.get(&latest.to_be_bytes())?.is_some());
                reader.sync_events()
            })?;
        }
        return db.sync_events();
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let db = Database::open(&path, true)?;
    let mut children = Vec::new();
    for _ in 0..8 {
        children.push(
            Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "processes_assign_unique_events_and_check_the_previous_value",
                ])
                .env(WORKER, &path)
                .stdout(std::process::Stdio::null())
                .spawn()?,
        );
    }
    for mut child in children {
        assert!(child.wait()?.success());
    }
    assert_eq!(db.watermarks()?, (160, 160));
    db.write(Buffered, |_| -> io::Result<()> { Ok(()) })?;
    assert!(path.metadata()?.len() < 2 * 1024 * 1024);
    let mut counts = BTreeMap::new();
    let events = db.scan(b"\0"..b"\x01", false, usize::MAX)?;
    assert_eq!(events.len(), 160);
    for (i, (key, bytes)) in events.into_iter().enumerate() {
        assert_eq!(key, (i as u64 + 1).to_be_bytes());
        assert_eq!(bytes, bytes[..4].repeat(512));
        *counts.entry(bytes[..4].to_vec()).or_insert(0) += 1;
    }
    assert_eq!(counts.len(), 8);
    assert!(counts.values().all(|n| *n == 20));
    Ok(())
}

#[test]
fn corrupted_zero_root_footer_is_rejected_without_losing_the_tree() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let db = Database::open(&path, true)?;
    db.write(Sync, |tx| -> io::Result<()> {
        tx.put(b"retained".to_vec(), b"value".to_vec());
        Ok(())
    })?;
    drop(db);

    let mut file = OpenOptions::new().read(true).write(true).open(&path)?;
    file.seek(std::io::SeekFrom::Start(8))?;
    let mut raw_end = [0; 8];
    file.read_exact(&mut raw_end)?;
    let end = u64::from_ne_bytes(raw_end);
    assert!(end > 16);
    file.seek(std::io::SeekFrom::Start(HEADER_BYTES + end - FOOTER))?;
    file.write_all(&[0; 16])?;
    file.sync_all()?;

    let error = Database::open(&path, false)
        .and_then(|db| db.get(b"retained"))
        .expect_err("zeroing a non-empty tree footer must not look empty");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    Ok(())
}

#[test]
fn truncated_published_frame_is_rejected_without_panicking() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let db = Database::open(&path, true)?;
    db.write(Sync, |tx| -> io::Result<()> {
        tx.put(b"retained".to_vec(), b"value".to_vec());
        tx.next_event();
        Ok(())
    })?;
    drop(db);

    let mut file = OpenOptions::new().read(true).write(true).open(&path)?;
    file.seek(std::io::SeekFrom::Start(8))?;
    let mut raw_end = [0; 8];
    file.read_exact(&mut raw_end)?;
    let end = u64::from_ne_bytes(raw_end);
    assert!(end > 16);
    file.set_len(HEADER_BYTES + end - 1)?;
    drop(file);

    let error = Database::open(&path, false)
        .and_then(|db| db.get(b"retained"))
        .expect_err("a truncated published frame must be rejected");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    Ok(())
}

#[test]
fn empty_tree_and_event_only_frames_remain_valid() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let db = Database::open(&path, true)?;
    db.write(Sync, |tx| -> io::Result<()> {
        tx.next_event();
        Ok(())
    })?;
    assert_eq!(db.watermarks()?, (1, 1));
    assert!(db.scan(b""..b"\xff", false, 8)?.is_empty());

    db.write(Sync, |tx| -> io::Result<()> {
        tx.put(b"temporary".to_vec(), b"value".to_vec());
        Ok(())
    })?;
    db.write(Sync, |tx| -> io::Result<()> {
        tx.delete(b"temporary".to_vec());
        Ok(())
    })?;
    assert_eq!(db.get(b"temporary")?, None);
    assert_eq!(db.watermarks()?, (1, 1));
    Ok(())
}

#[test]
fn damaged_root_and_child_offsets_return_storage_errors() -> io::Result<()> {
    for damage_child in [false, true] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.db");
        let db = Database::open(&path, true)?;
        db.write(Sync, |tx| -> io::Result<()> {
            for number in 0u32..100 {
                tx.put(number.to_be_bytes().to_vec(), vec![number as u8]);
            }
            Ok(())
        })?;
        drop(db);

        let mut file = OpenOptions::new().read(true).write(true).open(&path)?;
        file.seek(std::io::SeekFrom::Start(8))?;
        let mut raw_end = [0; 8];
        file.read_exact(&mut raw_end)?;
        let end = u64::from_ne_bytes(raw_end);
        let footer = HEADER_BYTES + end - FOOTER;
        file.seek(std::io::SeekFrom::Start(footer))?;
        let mut raw_root = [0; 8];
        file.read_exact(&mut raw_root)?;
        let root = u64::from_ne_bytes(raw_root);
        assert!(root > 0);
        if damage_child {
            // Internal page entry layout is [minimum-record, child-page].
            file.seek(std::io::SeekFrom::Start(HEADER_BYTES + root + 10))?;
            file.write_all(&u64::MAX.to_ne_bytes())?;
        } else {
            file.seek(std::io::SeekFrom::Start(footer))?;
            file.write_all(&u64::MAX.to_ne_bytes())?;
        }
        file.sync_all()?;
        drop(file);

        let error = Database::open(&path, false)
            .and_then(|db| db.scan(b""..b"\xff", false, usize::MAX))
            .expect_err("damaged index offsets must not be read as records");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
    Ok(())
}
