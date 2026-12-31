use aigit_store::{
    Database,
    Durability::{Buffered, Sync},
};
use std::{fs, io, path::Path};

fn header(path: &Path, offset: usize) -> u64 {
    use std::io::Read;
    let mut page = [0; 128];
    fs::File::open(path).unwrap().read_exact(&mut page).unwrap();
    u64::from_ne_bytes(page[offset..offset + 8].try_into().unwrap())
}

fn overwrite(db: &Database, byte: u8) -> io::Result<()> {
    db.write(Buffered, |tx| {
        tx.put(b"blob".to_vec(), vec![byte; 96 * 1024]);
        Ok(())
    })
}

#[test]
fn reclaim_preserves_every_record_and_both_watermarks() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let db = Database::open(&path, true)?;
    let peer = Database::open(&path, false)?;
    db.write(Sync, |tx| -> io::Result<()> {
        for n in 0u32..4200 {
            tx.put(n.to_be_bytes().to_vec(), vec![n as u8; n as usize % 29]);
        }
        tx.put(vec![], vec![]);
        tx.put(vec![255; 32], vec![0, 255]);
        tx.next_event();
        Ok(())
    })?;
    db.write(Buffered, |tx| -> io::Result<()> {
        for n in (0u32..4000).step_by(2) {
            tx.delete(n.to_be_bytes().to_vec());
        }
        tx.next_event();
        Ok(())
    })?;
    for n in 0..16 {
        overwrite(&db, n)?;
    }
    let before = db.scan(b""..&[255; 33], false, usize::MAX)?;
    assert_eq!(before.len(), 2203);
    let original = header(&path, 64);
    for _ in 0..16 {
        overwrite(&peer, 15)?;
        if header(&path, 64) != original {
            break;
        }
    }
    assert!(header(&path, 64) > original);
    let reopened = Database::open(&path, false)?;
    for handle in [&db, &peer, &reopened] {
        assert_eq!(handle.scan(b""..&[255; 33], false, usize::MAX)?, before);
        assert_eq!(handle.watermarks()?, (2, 1));
    }
    db.write(Sync, |tx| -> io::Result<()> {
        assert_eq!(tx.next_event(), 3);
        tx.put(vec![255; 32], vec![3]);
        Ok(())
    })?;
    assert_eq!(reopened.get(&[255; 32])?, Some(vec![3]));
    assert_eq!(peer.watermarks()?, (3, 3));
    Ok(())
}

#[test]
fn late_reader_sync_never_publishes_an_offset_in_a_different_file() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let db = Database::open(&path, true)?;
    let peer = Database::open(&path, false)?;
    db.write(Buffered, |tx| -> io::Result<()> {
        tx.put(b"blob".to_vec(), vec![0; 800 * 1024]);
        tx.next_event();
        Ok(())
    })?;
    db.read(|old| -> io::Result<()> {
        peer.write(Buffered, |tx| -> io::Result<()> {
            tx.next_event();
            Ok(())
        })?;
        for n in 1..=40 {
            overwrite(&peer, n)?;
        }
        if !cfg!(windows) {
            assert!(header(&path, 64) >= 2);
            assert!(header(&path, 8) < 800 * 1024);
        }
        assert_eq!(old.get(b"blob")?, Some(vec![0; 800 * 1024]));
        assert_eq!(old.watermarks()?, (1, 0));
        old.sync_events()?;
        assert_eq!(old.watermarks()?, (1, 0));
        assert_eq!(peer.watermarks()?, (2, 1));
        Ok(())
    })?;
    overwrite(&db, 41)?;
    assert!(header(&path, 64) > 0);
    let reopened = Database::open(&path, false)?;
    assert_eq!(reopened.watermarks()?, (2, 1));
    assert_eq!(reopened.get(b"blob")?, Some(vec![41; 96 * 1024]));
    Ok(())
}

#[test]
fn dropping_the_last_key_preserves_the_sequence_and_empty_root() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let db = Database::open(&path, true)?;
    // End the first frame just before the inspection threshold. The
    // deletion pushes it over, so the next write packs an empty root.
    db.write(Sync, |tx| -> io::Result<()> {
        tx.put(b"blob".to_vec(), vec![7; 512 * 1024 - 96]);
        tx.next_event();
        Ok(())
    })?;
    db.write(Buffered, |tx| -> io::Result<()> {
        tx.next_event();
        tx.delete(b"blob".to_vec());
        Ok(())
    })?;
    db.write(Buffered, |_| -> io::Result<()> { Ok(()) })?;
    assert_eq!(header(&path, 64), 1);
    assert_eq!(path.metadata()?.len(), 4096 + 48);
    let reopened = Database::open(&path, false)?;
    assert_eq!(reopened.watermarks()?, (2, 1));
    assert_eq!(reopened.get(b"blob")?, None);
    assert!(reopened.scan(b""..b"z", false, 1)?.is_empty());
    Ok(())
}

#[test]
fn append_only_growth_is_not_rewritten_and_an_invalid_old_frame_is_never_resealed() -> io::Result<()>
{
    use std::io::{Seek, SeekFrom, Write};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let db = Database::open(&path, true)?;
    for n in 0..12 {
        db.write(Buffered, |tx| -> io::Result<()> {
            tx.put(vec![n], vec![n; 64 * 1024]);
            Ok(())
        })?;
    }
    assert_eq!(header(&path, 64), 0);
    let threshold = header(&path, 72);
    assert!(threshold > header(&path, 8));
    while header(&path, 8) < threshold {
        overwrite(&db, 8)?;
    }
    let mut file = fs::OpenOptions::new().write(true).open(&path)?;
    file.seek(SeekFrom::Start(8192))?;
    file.write_all(&[99])?;
    drop(file);
    let before = fs::read(&path)?;
    let error = overwrite(&db, 9).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(before == fs::read(&path)?);
    Ok(())
}

#[test]
fn compaction_must_not_hide_a_broken_checkpoint_on_an_open_handle() -> io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    for (at, value) in [(16, 1u64), (24, 1), (24, u64::MAX)] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.db");
        let db = Database::open(&path, true)?;
        for n in 0..6 {
            overwrite(&db, n)?;
        }
        let mut file = fs::OpenOptions::new().write(true).open(&path)?;
        file.seek(SeekFrom::Start(at))?;
        file.write_all(&value.to_ne_bytes())?;
        drop(file);
        let before = fs::read(&path)?;
        assert_eq!(
            overwrite(&db, 9).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(before == fs::read(&path)?);
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn aliases_replace_the_target_once_and_retired_bytes_never_change() -> io::Result<()> {
    use std::io::{Read, Seek};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let link = dir.path().join("alias");
    let db = Database::open(&path, true)?;
    std::os::unix::fs::symlink(&path, &link)?;
    let alias = Database::open(&link, false)?;
    let mut retired = fs::File::open(&path)?;
    for n in 0..7 {
        overwrite(&alias, n)?;
    }
    assert!(link.is_symlink());
    assert_eq!(header(&path, 64), 1);
    let mut before = vec![];
    retired.read_to_end(&mut before)?;
    overwrite(&db, 8)?;
    assert_eq!(alias.get(b"blob")?, Some(vec![8; 96 * 1024]));
    retired.rewind()?;
    let mut after = vec![];
    retired.read_to_end(&mut after)?;
    assert!(before == after);
    Ok(())
}
