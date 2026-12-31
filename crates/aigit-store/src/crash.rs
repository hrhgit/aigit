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
