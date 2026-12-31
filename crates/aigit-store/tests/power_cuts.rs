//! Model a disk as old or new pages at each write barrier. The oracle uses the
//! actual source bytes and transaction contents, never the journal checksum.
use aigit_store::{
    Database,
    Durability::{Buffered, Sync},
    Record,
};
use std::{fs, io, path::Path};

const PAGE: usize = 4096;
const END: usize = 8;
const DURABLE: usize = 16;
const SYNCED: usize = 24;

fn word(image: &[u8], at: usize) -> usize {
    u64::from_ne_bytes(image[at..at + 8].try_into().unwrap()) as usize
}

fn set(image: &mut [u8], at: usize, value: usize) {
    image[at..at + 8].copy_from_slice(&(value as u64).to_ne_bytes());
}

fn rows(db: &Database) -> io::Result<Vec<Record>> {
    db.scan(b""..b"\xff", false, usize::MAX)
}

fn old_state(db: &Database, padding: usize) -> io::Result<()> {
    db.write(Sync, |tx| {
        tx.put(b"old".to_vec(), vec![3; padding]);
        tx.put(b"event1".to_vec(), b"issued".to_vec());
        assert_eq!(tx.next_event(), 1);
        Ok(())
    })
}

fn new_state(db: &Database) -> io::Result<()> {
    db.write(Buffered, |tx| {
        tx.delete(b"old".to_vec());
        tx.put(b"event2".to_vec(), b"second".to_vec());
        tx.put(b"event3".to_vec(), b"third".to_vec());
        // An interior page contains only data. Structural checks on the
        // remaining pages would accept the right keys with the wrong value.
        tx.put(b"large".to_vec(), vec![81; 2 * PAGE]);
        for i in 1..=96u8 {
            tx.put(vec![b'k', i], vec![i; 25]);
        }
        assert_eq!(tx.next_event(), 2);
        assert_eq!(tx.next_event(), 3);
        Ok(())
    })
}

#[test]
fn every_page_subset_during_growth_is_an_entire_old_or_new_transaction() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("journal");
    let db = Database::open(&path, true)?;
    // Last old and first new record share a page. The remaining pages are
    // in the next allocation window, and include internal pages and a root.
    old_state(&db, 256 * 1024 - 512)?;
    let old = fs::read(&path)?;
    let before = rows(&db)?;
    new_state(&db)?;
    let new = fs::read(&path)?;
    let after = rows(&db)?;
    drop(db);
    let start = PAGE + word(&old, END);
    let end = PAGE + word(&new, END);
    assert!(start < old.len() && old.len() < end);
    let pages = start / PAGE..end.div_ceil(PAGE);
    assert!(pages.len() >= 4);
    eprintln!(
        "{} data pages, {} disk images",
        pages.len(),
        6 << pages.len()
    );
    let copy = dir.path().join("power-cut");
    for mask in 0..1 << pages.len() {
        let mut disk = old.clone();
        disk.resize(new.len(), 0);
        for (bit, page) in pages.clone().enumerate() {
            if mask & (1 << bit) != 0 {
                let range = page * PAGE..(page + 1) * PAGE;
                disk[range.clone()].copy_from_slice(&new[range]);
            }
        }
        for published in [false, true] {
            set(
                &mut disk,
                END,
                word(if published { &new } else { &old }, END),
            );
            for len in [old.len(), end - 1, new.len()] {
                let complete = published && len >= end && disk[start..end] == new[start..end];
                fs::write(&copy, &disk[..len])?;
                let recovered = Database::open(&copy, false)?;
                let context = format!("pages {mask:b}, published {published}, length {len}");
                assert_eq!(
                    recovered.watermarks()?,
                    (if complete { 3 } else { 1 }, 1),
                    "{context}"
                );
                let expected = if complete { &after } else { &before };
                assert!(rows(&recovered)? == *expected, "mixed state: {context}");
                drop(recovered);
                assert_eq!(
                    word(&fs::read(&copy)?, END),
                    if complete { end } else { start } - PAGE
                );
                let reopened = Database::open(&copy, false)?;
                assert!(rows(&reopened)? == *expected, "second restart: {context}");
                reopened.write(Buffered, |tx| -> io::Result<()> {
                    let next = tx.next_event();
                    assert_eq!(next, if complete { 4 } else { 2 });
                    tx.put(b"resumed".to_vec(), vec![1]);
                    Ok(())
                })?;
                assert_eq!(reopened.get(b"event1")?.unwrap(), b"issued");
            }
        }
    }
    Ok(())
}

fn check_damage(path: &Path, image: &[u8]) -> io::Result<()> {
    fs::write(path, image)?;
    for create in [false, true] {
        let error = Database::open(path, create)
            .and_then(|db| db.watermarks())
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(fs::read(path)? == image, "modified corrupt original");
    }
    Ok(())
}

#[test]
fn sync_barriers_protect_bytes_even_when_event_progress_or_end_lags() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let db = Database::open(&path, true)?;
    old_state(&db, 64)?;
    let old = fs::read(&path)?;
    new_state(&db)?;
    db.sync_events()?;
    let expected = rows(&db)?;
    drop(db);
    let synced = fs::read(&path)?;
    assert_eq!(word(&synced, SYNCED), word(&synced, END));
    let complete = word(&synced, END);
    // After the data flush, the checkpoint can still be old. A new event
    // watermark can only be written AFTER the new checkpoint is flushed.
    for (checkpoint, end, durable) in [
        (word(&old, END), complete, 1),
        (complete, complete, 1),
        (complete, word(&old, END), 1),
        (complete, word(&old, END), 3),
        (complete, complete, 3),
    ] {
        let mut disk = synced.clone();
        set(&mut disk, END, end);
        set(&mut disk, SYNCED, checkpoint);
        set(&mut disk, DURABLE, durable);
        fs::write(&path, disk)?;
        let db = Database::open(&path, false)?;
        assert_eq!(rows(&db)?, expected);
        assert_eq!(db.watermarks()?, (3, durable as u64));
        db.write(Buffered, |tx| -> io::Result<()> {
            assert_eq!(tx.next_event(), 4);
            Ok(())
        })?;
    }
    let mut damaged = synced.clone();
    set(&mut damaged, DURABLE, 1);
    let pos = damaged.windows(6).position(|w| w == b"issued").unwrap();
    damaged[pos] ^= 0x20;
    check_damage(&path, &damaged)?;
    check_damage(&path, &synced[..PAGE + complete - 1])?;
    for (at, value) in [
        (SYNCED, complete - 1),
        (DURABLE, 4),
        (SYNCED, word(&old, END)),
    ] {
        let mut disk = synced.clone();
        set(&mut disk, at, value);
        check_damage(&path, &disk)?;
    }
    Ok(())
}

#[test]
fn a_hole_stops_recovery_even_with_valid_later_frames_and_equal_size_payloads() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let db = Database::open(&path, true)?;
    old_state(&db, 50)?;
    let append = |value: &[u8]| {
        db.write(Buffered, |tx| -> io::Result<()> {
            let seq = tx.next_event();
            tx.put(vec![seq as u8], value.to_vec());
            Ok(())
        })
    };
    append(b"retained")?;
    let good = rows(&db)?;
    let prefix = word(&fs::read(&path)?, END);
    append(b"torn-equal-size")?;
    append(b"intact but later")?;
    drop(db);
    let mut disk = fs::read(&path)?;
    let at = disk
        .windows(15)
        .position(|w| w == b"torn-equal-size")
        .unwrap();
    disk[at] ^= 1;
    fs::write(&path, &disk)?;
    let db = Database::open(&path, false)?;
    assert_eq!(db.watermarks()?, (2, 1));
    assert_eq!(rows(&db)?, good);
    assert_eq!(word(&fs::read(&path)?, END), prefix);
    db.write(Sync, |tx| -> io::Result<()> {
        assert_eq!(tx.next_event(), 3);
        tx.put(vec![3], b"new-payload".to_vec());
        Ok(())
    })?;
    drop(db);
    let db = Database::open(&path, false)?;
    assert_eq!(db.watermarks()?, (3, 3));
    assert_eq!(db.get(&[3])?.unwrap(), b"new-payload");
    assert!(db.get(&[4])?.is_none());
    Ok(())
}

#[test]
fn no_event_sync_protects_a_later_frame_with_the_same_sequence() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let db = Database::open(&path, true)?;
    old_state(&db, 32)?;
    db.write(Sync, |tx| -> io::Result<()> {
        tx.put(b"fact".to_vec(), b"silent-commit".to_vec());
        Ok(())
    })?;
    drop(db);
    let mut disk = fs::read(&path)?;
    let at = disk
        .windows(13)
        .position(|w| w == b"silent-commit")
        .unwrap();
    disk[at] ^= 1;
    check_damage(&path, &disk)
}

#[test]
fn a_second_cut_cannot_resurrect_a_discarded_frame_of_the_same_size() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let db = Database::open(&path, true)?;
    old_state(&db, 50)?;
    let old = fs::read(&path)?;
    let append = |db: &Database, value: u8| {
        db.write(Buffered, |tx| -> io::Result<()> {
            assert_eq!(tx.next_event(), 2);
            tx.put(b"second".to_vec(), vec![value; 2 * PAGE]);
            Ok(())
        })
    };
    append(&db, 42)?;
    drop(db);
    let mut abandoned = fs::read(&path)?;
    let new_end = word(&abandoned, END);
    let old_end = word(&old, END);
    // First cut saves an entire frame but loses publication.
    set(&mut abandoned, END, old_end);
    fs::write(&path, abandoned)?;
    let db = Database::open(&path, false)?;
    assert_eq!(db.get(b"second")?, None);
    assert_eq!(db.recovered_tail(), Some((old_end as u64, old_end as u64)));
    let mut stable_bytes = fs::read(&path)?;
    append(&db, 43)?;
    drop(db);
    assert_eq!(word(&fs::read(&path)?, END), new_end);
    // Second cut saves only END at precisely the same byte offset.
    set(&mut stable_bytes, END, new_end);
    fs::write(&path, stable_bytes)?;
    let reopened = Database::open(&path, false)?;
    assert_eq!(
        reopened.recovered_tail(),
        Some((new_end as u64, old_end as u64))
    );
    assert_eq!(reopened.watermarks()?, (1, 1));
    assert_eq!(reopened.get(b"second")?, None);
    append(&reopened, 44)?;
    reopened.sync_events()?;
    assert_eq!(reopened.get(b"second")?, Some(vec![44; 2 * PAGE]));
    Ok(())
}

#[test]
fn a_new_boot_or_unknown_session_checks_even_with_unchanged_metadata() -> io::Result<()> {
    for session in [Some(2), None] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.db");
        let db = Database::open_in_session(&path, true, Some(1))?;
        old_state(&db, 40)?;
        let before = rows(&db)?;
        new_state(&db)?;
        drop(db);
        let modified = path.metadata()?.modified()?;
        let mut disk = fs::read(&path)?;
        let at = disk.windows(6).position(|w| w == b"second").unwrap();
        disk[at] ^= 1;
        fs::write(&path, disk)?;
        fs::File::options()
            .write(true)
            .open(&path)?
            .set_modified(modified)?;
        let db = Database::open_in_session(&path, false, session)?;
        assert!(db.recovered_tail().is_some());
        assert_eq!(rows(&db)?, before);
        assert_eq!(db.watermarks()?, (1, 1));
    }
    Ok(())
}

#[test]
fn concurrent_cold_openers_share_one_repair_before_resuming_writes() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let db = Database::open(&path, true)?;
    old_state(&db, 40)?;
    new_state(&db)?;
    drop(db);
    let mut disk = fs::read(&path)?;
    let end = word(&disk, END);
    disk[PAGE + end - 1] ^= 1;
    fs::write(&path, disk)?;
    let start = std::sync::Barrier::new(8);
    let open = || -> io::Result<bool> {
        start.wait();
        let db = Database::open_in_session(&path, false, Some(2))?;
        let repaired = db.recovered_tail().is_some();
        db.write(Buffered, |tx| -> io::Result<()> {
            assert_eq!(tx.get(b"event1")?.unwrap(), b"issued");
            assert_eq!(tx.get(b"event2")?, None);
            let seq = tx.next_event();
            tx.put(seq.to_be_bytes().to_vec(), vec![seq as u8]);
            Ok(())
        })?;
        Ok(repaired)
    };
    let repairs = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8).map(|_| scope.spawn(open)).collect();
        threads
            .into_iter()
            .map(|t| t.join().unwrap().unwrap() as usize)
            .sum::<usize>()
    });
    assert_eq!(repairs, 1);
    let db = Database::open(&path, false)?;
    assert_eq!(db.watermarks()?, (9, 1));
    for seq in 2u64..=9 {
        assert_eq!(db.get(&seq.to_be_bytes())?, Some(vec![seq as u8]));
    }
    Ok(())
}
