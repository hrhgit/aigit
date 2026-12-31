//! A separate process parks at the requested instruction until the parent
//! kills it. Neither the lock guard nor file destructors run in the child.
use super::{Database, Durability::Sync};
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

const TARGET: &str = "AIGIT_STORE_KILL_STEP";
const PATH: &str = "AIGIT_STORE_KILL_IMAGE";

pub(super) fn point(name: &str) {
    if std::env::var(TARGET).as_deref() == Ok(name) {
        println!("\n{name}");
        io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    }
}

fn commit(db: &Database, value: u8) -> io::Result<()> {
    db.write(Sync, |tx| {
        let seq = tx.next_event();
        tx.put(seq.to_be_bytes().to_vec(), vec![value]);
        tx.put(b"head".to_vec(), vec![value]);
        if value == 2 {
            tx.put(b"large".to_vec(), vec![42; 300 * 1024]);
        }
        Ok(())
    })
}

fn kill_at(path: &Path, step: &str) -> io::Result<()> {
    let mut child = Command::new(std::env::current_exe()?)
        .args(["--exact", "crash::kill_writer_and_reopen", "--nocapture"])
        .env(TARGET, step)
        .env(PATH, path)
        .stdout(Stdio::piped())
        .spawn()?;
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        if line? == step {
            child.kill()?;
            assert!(!child.wait()?.success());
            return Ok(());
        }
    }
    panic!("child exited before {step}: {}", child.wait()?);
}

#[test]
fn kill_writer_and_reopen() -> io::Result<()> {
    if let Some(path) = std::env::var_os(PATH) {
        let db = Database::open(path.as_ref(), false)?;
        return commit(&db, 2);
    }
    for (step, visible, durable) in [
        ("reserved", 1, 1),
        ("partial", 1, 1),
        ("written", 1, 1),
        ("published", 2, 1),
        ("data_synced", 2, 1),
        ("checkpoint", 2, 1),
        ("checkpoint_synced", 2, 1),
        ("durable", 2, 2),
    ] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.db");
        let peer = Database::open(&path, true)?;
        commit(&peer, 1)?;
        kill_at(&path, step)?;
        assert_eq!(peer.watermarks()?, (visible, durable), "{step}");
        let reopened = Database::open(&path, false)?;
        assert_eq!(reopened.watermarks()?, (visible, durable), "{step}");
        assert_eq!(reopened.get(b"head")?, Some(vec![visible as u8]));
        let large = reopened.get(b"large")?;
        assert_eq!(large, (visible == 2).then(|| vec![42; 300 * 1024]));
        commit(&reopened, 3)?;
        assert_eq!(peer.watermarks()?, (visible + 1, visible + 1));
        assert_eq!(peer.get(&1u64.to_be_bytes())?, Some(vec![1]));
        assert_eq!(peer.get(&(visible + 1).to_be_bytes())?, Some(vec![3]));
    }
    Ok(())
}

#[test]
fn already_open_writer_takes_over_after_unpublished_append() -> io::Result<()> {
    for step in ["partial", "written"] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.db");
        let peer = Database::open(&path, true)?;
        commit(&peer, 1)?;
        kill_at(&path, step)?;
        // No new opener has had a chance to clean the abandoned large value.
        commit(&peer, 3)?;
        let disk = std::fs::read(&path)?;
        let end = u64::from_ne_bytes(disk[8..16].try_into().unwrap()) as usize;
        assert!(disk[4096 + end..].iter().all(|byte| *byte == 0));
        let reopened = Database::open(&path, false)?;
        assert_eq!(reopened.watermarks()?, (2, 2));
        assert_eq!(reopened.get(&2u64.to_be_bytes())?, Some(vec![3]));
        assert_eq!(reopened.get(b"large")?, None);
    }
    Ok(())
}

#[test]
fn recovery_is_itself_restartable() -> io::Result<()> {
    for step in ["rewound", "cleared", "cleanup_synced"] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.db");
        let db = Database::open(&path, true)?;
        commit(&db, 1)?;
        drop(db);
        kill_at(&path, "written")?;
        kill_at(&path, step)?;
        let reopened = Database::open(&path, false)?;
        assert_eq!(reopened.watermarks()?, (1, 1));
        assert_eq!(reopened.get(b"head")?, Some(vec![1]));
        assert_eq!(reopened.get(b"large")?, None);
        commit(&reopened, 3)?;
        assert_eq!(reopened.get(&2u64.to_be_bytes())?, Some(vec![3]));
    }
    Ok(())
}

fn ready_for_compaction(path: &Path) -> io::Result<Database> {
    let db = Database::open(path, true)?;
    db.write(Sync, |tx| -> io::Result<()> {
        tx.put(b"first".to_vec(), tx.next_event().to_be_bytes().to_vec());
        tx.put(b"replace".to_vec(), vec![1; 510 * 1024]);
        Ok(())
    })?;
    db.write(super::Durability::Buffered, |tx| -> io::Result<()> {
        tx.put(b"replace".to_vec(), vec![2; 9000]);
        tx.put(b"second".to_vec(), tx.next_event().to_be_bytes().to_vec());
        Ok(())
    })?;
    Ok(db)
}

#[test]
fn killed_compactor_only_leaves_a_complete_database_and_can_retry() -> io::Result<()> {
    for (step, switched) in [
        ("compact_marked", false),
        ("compact_staged", false),
        ("compact_created", false),
        ("compact_header", false),
        ("compact_partial", false),
        ("compact_written", false),
        ("compact_synced", false),
        ("compact_verified", false),
        ("compact_replaced", true),
        ("compact_directory", true),
        ("compact_installed", true),
    ] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.db");
        let peer = ready_for_compaction(&path)?;
        let before = peer.scan(b""..b"z", false, usize::MAX)?;
        kill_at(&path, step)?;
        assert_eq!(path.metadata()?.len() < 16384, switched, "{step}");
        let reopened = Database::open(&path, false)?;
        for db in [&peer, &reopened] {
            assert_eq!(db.scan(b""..b"z", false, usize::MAX)?, before, "{step}");
            assert_eq!(db.watermarks()?, (2, 1), "{step}");
        }
        commit(&peer, 3)?;
        assert_eq!(reopened.watermarks()?, (3, 3));
        assert_eq!(reopened.get(&3u64.to_be_bytes())?, Some(vec![3]));
        assert!(path.metadata()?.len() < 512 * 1024);
        assert_eq!(dir.path().read_dir()?.count(), 2, "scratch after {step}");
    }
    Ok(())
}

#[test]
fn power_loss_can_save_any_uninstalled_page_but_only_publish_a_synced_image() -> io::Result<()> {
    use std::fs;
    let source = tempfile::tempdir()?;
    let path = source.path().join("state.db");
    let db = ready_for_compaction(&path)?;
    let expected = db.scan(b""..b"z", false, usize::MAX)?;
    drop(db);
    // The real writer has synced and verified the replacement but has not
    // renamed it. Prior to sync even a fully populated scratch is invisible.
    kill_at(&path, "compact_verified")?;
    let old = fs::read(&path)?;
    let stage = u64::from_ne_bytes(old[88..96].try_into().unwrap());
    let name = format!("state.db.{stage:016x}.compact");
    let new = fs::read(source.path().join(&name))?;
    let pages = new.len().div_ceil(4096);
    assert_eq!(pages, 4);
    let verify = |copy: &Path, switched: bool| -> io::Result<()> {
        let recovered = Database::open(copy, false)?;
        assert_eq!(copy.metadata()?.len() < 16384, switched);
        assert_eq!(recovered.watermarks()?, (2, 1));
        assert_eq!(recovered.scan(b""..b"z", false, usize::MAX)?, expected);
        commit(&recovered, 3)?;
        drop(recovered);
        assert_eq!(Database::open(copy, false)?.watermarks()?, (3, 3));
        assert_eq!(copy.parent().unwrap().read_dir()?.count(), 2);
        Ok(())
    };
    for mask in 0..1 << pages {
        let mut scratch = new.clone();
        for (i, page) in scratch.chunks_mut(4096).enumerate() {
            if mask & (1 << i) == 0 {
                page.fill(0);
            }
        }
        for len in [new.len() - 1, new.len()] {
            let dir = tempfile::tempdir()?;
            let copy = dir.path().join("state.db");
            fs::write(&copy, &old)?;
            fs::write(dir.path().join(&name), &scratch[..len])?;
            verify(&copy, false)?;
        }
    }
    // Atomic rename can leave just the old name or just the complete new
    // image. The directory sync marker itself may or may not have persisted.
    for disk in [&old, &new] {
        for marker in [0u64, 1] {
            let dir = tempfile::tempdir()?;
            let copy = dir.path().join("state.db");
            let mut image = disk.clone();
            image[80..88].copy_from_slice(&marker.to_ne_bytes());
            fs::write(&copy, image)?;
            verify(&copy, disk == &new)?;
        }
    }
    // The checkpoint covers the complete replacement even when DURABLE
    // lags. Damage here cannot be treated as a disposable buffered suffix.
    let mut corrupt = new;
    corrupt[8192] ^= 1;
    fs::write(&path, &corrupt)?;
    let error = Database::open(&path, false).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(fs::read(&path)?, corrupt);
    Ok(())
}

thread_local! {
    pub(super) static LOCK_TIME: std::cell::Cell<std::time::Duration> = const {
        std::cell::Cell::new(std::time::Duration::ZERO)
    };
}

// The optional fixture is a closed copy from an actual kernel center. Its
// indexes all have a one-byte tag below 255. Never open the input for writes.
#[test]
fn timed_replacement_of_a_database_copy() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let source = match std::env::var_os("AIGIT_STORE_BENCH_COPY") {
        Some(path) => std::path::PathBuf::from(path),
        None => {
            let path = dir.path().join("seed");
            drop(ready_for_compaction(&path)?);
            path
        }
    };
    let path = dir.path().join("state.db");
    let size = std::fs::copy(source, &path)?;
    let db = Database::open(&path, false)?;
    let before = db.scan(b""..b"\xff", false, usize::MAX)?;
    let marks = db.watermarks()?;
    let start = std::time::Instant::now();
    db.write(super::Durability::Buffered, |_| -> io::Result<()> {
        Ok(())
    })?;
    let elapsed = start.elapsed();
    let held = LOCK_TIME.get();
    assert!(!held.is_zero() && held <= elapsed);
    let after = path.metadata()?.len();
    assert!(after < size);
    let reopened = Database::open(&path, false)?;
    assert_eq!(marks, reopened.watermarks()?);
    assert!(before == reopened.scan(b""..b"\xff", false, usize::MAX)?);
    println!(
        "copy {size} {after} {} {marks:?} {} {}",
        before.len(),
        elapsed.as_nanos(),
        held.as_nanos()
    );
    Ok(())
}
